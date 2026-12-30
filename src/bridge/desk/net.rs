// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ALPN: &[u8] = b"niri-bridge/desk/1";
const TIMEOUT: Duration = Duration::from_secs(2);
pub(super) type Link = Box<dyn Duplex>;
pub(super) trait Duplex: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Duplex for T {}

pub(super) fn peer<'a>(cfg: &'a Config, id: &str) -> Result<(&'a str, CertificateDer<'static>)> {
    let saved = cfg
        .paired_devices
        .iter()
        .find(|p| p.fingerprint == id)
        .context("unknown desk member")?;
    let cert = transport::load_certificate(&saved.certificate)?;
    ensure!(digest(&cert) == id, "peer_certificate_changed");
    Ok((&saved.name, cert))
}

pub(super) async fn connect(p: &Profile, cfg: &Config, local: &Identity) -> Result<Link> {
    let (name, cert) = peer(cfg, &p.hub)?;
    let mut client = transport::client_config(local, cert)?;
    Arc::get_mut(&mut client).unwrap().alpn_protocols = vec![ALPN.to_vec()];
    let stream = tokio::net::TcpStream::connect(&p.address).await?;
    stream.set_nodelay(true)?;
    let tls = tokio_rustls::TlsConnector::from(client)
        .connect(ServerName::try_from(name.to_owned())?, stream)
        .await?;
    ensure!(
        tls.get_ref().1.alpn_protocol() == Some(ALPN)
            && tls
                .get_ref()
                .1
                .peer_certificates()
                .is_some_and(|c| c.len() == 1 && digest(&c[0]) == p.hub),
        "wrong desk"
    );
    Ok(Box::new(tls))
}

pub(super) async fn accept(
    p: &Profile,
    cfg: &Config,
    local: &Identity,
    tx: mpsc::Sender<router::Event>,
) -> Result<()> {
    let certs = p
        .members
        .iter()
        .filter(|id| **id != p.hub)
        .map(|id| peer(cfg, id).map(|(_, c)| c))
        .collect::<Result<Vec<_>>>()?;
    if certs.is_empty() {
        return std::future::pending().await;
    }
    let server = transport::server_for(local, certs, vec![ALPN.to_vec()])?;
    let listener = TcpListener::bind(&p.address).await?;
    let mut jobs = tokio::task::JoinSet::new();
    let mut serial = 1u64;
    loop {
        tokio::select! {
            _=jobs.join_next(),if !jobs.is_empty()=>{},
            stream=listener.accept(),if jobs.len()<32=>{
                let (stream,_)=stream?;
                stream.set_nodelay(true)?;
                let tls=tokio_rustls::TlsAcceptor::from(server.clone());
                let tx=tx.clone();
                serial+=1;
                jobs.spawn(async move {
                    let Ok(Ok(link))=timeout(TIMEOUT,tls.accept(stream)).await else{return};
                    let conn=&link.get_ref().1;
                    if conn.alpn_protocol()!=Some(ALPN){return}
                    let Some([cert])=conn.peer_certificates() else{return};
                    let id=digest(cert);
                    let _=serve(Box::new(link),id,serial,tx).await;
                });
            }
        }
    }
}

async fn read<T: serde::de::DeserializeOwned>(stream: &mut (impl AsyncRead + Unpin)) -> Result<T> {
    let n = stream.read_u32().await? as usize;
    ensure!(
        (1..=protocol::MAX_FRAME_BYTES).contains(&n),
        "bad desk frame"
    );
    let mut data = vec![0; n];
    stream.read_exact(&mut data).await?;
    Ok(serde_json::from_slice(&data)?)
}

async fn write<T: Serialize>(stream: &mut (impl AsyncWrite + Unpin), item: &T) -> Result<()> {
    let data = serde_json::to_vec(item)?;
    ensure!(data.len() <= protocol::MAX_FRAME_BYTES, "bad desk frame");
    stream.write_u32(data.len() as u32).await?;
    stream.write_all(&data).await?;
    stream.flush().await?;
    Ok(())
}

pub(super) type Writer<T> = mpsc::Sender<(Instant, T)>;
pub(super) fn enqueue<T>(tx: &Writer<T>, item: T) -> Result<()> {
    tx.try_send((Instant::now(), item))
        .map_err(|_| anyhow::anyhow!("slow desk endpoint"))
}
async fn writer<T: Serialize>(
    mut stream: tokio::io::WriteHalf<Link>,
    mut rx: mpsc::Receiver<(Instant, T)>,
) -> Result<()> {
    while let Some((at, item)) = rx.recv().await {
        ensure!(at.elapsed() < Duration::from_millis(200), "stale input");
        timeout(Duration::from_millis(200), write(&mut stream, &item)).await??;
    }
    Ok(())
}

// Each read runs to completion. Cancelling a partial frame always closes its TLS stream.
pub(super) async fn serve(
    link: Link,
    id: String,
    serial: u64,
    tx: mpsc::Sender<router::Event>,
) -> Result<()> {
    let (mut reader, out) = tokio::io::split(link);
    let (send, rx) = mpsc::channel(512);
    let join = timeout(TIMEOUT, read::<Up>(&mut reader)).await??;
    tx.send(router::Event::New(id.clone(), serial, send, join))
        .await
        .map_err(|_| anyhow::anyhow!("desk stopped"))?;
    tokio::select! {
        _=writer(out,rx)=>{},
        _=async{
            while let Ok(Ok(msg))=timeout(TIMEOUT,read(&mut reader)).await {
                if tx.try_send(router::Event::Frame(id.clone(),serial,Instant::now(),msg)).is_err(){break}
            }
        }=>{}
    }
    let _ = tx.send(router::Event::Gone(id, serial)).await;
    Ok(())
}

pub(super) async fn pump(
    link: Link,
    rx: mpsc::Receiver<(Instant, Up)>,
    tx: Writer<Down>,
) -> Result<()> {
    let (mut reader, out) = tokio::io::split(link);
    tokio::select! {
        r=writer(out,rx)=>r,
        r=async{
            loop {
                let msg=timeout(TIMEOUT,read(&mut reader)).await??;
                enqueue(&tx,msg)?;
            }
        }=>r
    }
}
