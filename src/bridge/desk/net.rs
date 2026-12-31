// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use rustls::pki_types::{CertificateDer, ServerName};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const ALPN: &[u8] = b"niri-bridge/desk/1";
const V2: &[u8] = b"niri-bridge/desk/2";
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

pub(super) async fn connect(p: &Profile, cfg: &Config, local: &Identity) -> Result<(Link, bool)> {
    connect_to(p, cfg, local, false).await
}

async fn connect_to(
    p: &Profile,
    cfg: &Config,
    local: &Identity,
    recovered: bool,
) -> Result<(Link, bool)> {
    let (name, cert) = peer(cfg, &p.hub)?;
    let mut client = transport::client_config(local, cert)?;
    Arc::get_mut(&mut client).unwrap().alpn_protocols = if recovered {
        vec![V2.to_vec()]
    } else {
        vec![V2.to_vec(), ALPN.to_vec()]
    };
    let stream = tokio::net::TcpStream::connect(&p.address).await?;
    stream.set_nodelay(true)?;
    let tls = tokio_rustls::TlsConnector::from(client)
        .connect(ServerName::try_from(name.to_owned())?, stream)
        .await?;
    ensure!(
        matches!(tls.get_ref().1.alpn_protocol(), Some(V2) | Some(ALPN))
            && tls
                .get_ref()
                .1
                .peer_certificates()
                .is_some_and(|c| c.len() == 1 && digest(&c[0]) == p.hub),
        "wrong desk"
    );
    let modern = tls.get_ref().1.alpn_protocol() == Some(V2);
    Ok((Box::new(tls), modern))
}

// Use the original port and complete the same pinned TLS handshake. A lookup
// cannot add a member, replace a certificate, edit a desk or start sharing.
pub(super) async fn connect_or_find(
    p: &Profile,
    cfg: &Config,
    local: &Identity,
    next_lookup: &mut Instant,
) -> Result<(Link, bool)> {
    let first = timeout(Duration::from_secs(4), connect(p, cfg, local)).await;
    let error = match first {
        Ok(Ok(link)) => return Ok(link),
        Ok(Err(error)) if connection_error_code(&error) != "connection_failed" => {
            return Err(error);
        }
        Ok(Err(error)) => error,
        Err(error) => error.into(),
    };
    if Instant::now() < *next_lookup {
        return Err(error);
    }
    *next_lookup = Instant::now() + Duration::from_secs(20);
    let (name, _) = peer(cfg, &p.hub)?;
    let mut address = p.address.parse::<std::net::SocketAddrV4>()?;
    let Ok(Some(found)) = timeout(
        Duration::from_secs(3),
        discovery::alternate(name, *address.ip()),
    )
    .await
    else {
        return Err(error);
    };
    address.set_ip(found);
    let mut candidate = p.clone();
    candidate.address = address.to_string();
    timeout(
        Duration::from_secs(4),
        connect_to(&candidate, cfg, local, true),
    )
    .await?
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
    let server = transport::server_for(local, certs, vec![V2.to_vec(), ALPN.to_vec()])?;
    let listener = TcpListener::bind(&p.address).await?;
    let profile = Arc::new(p.clone());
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
                let profile=profile.clone();
                serial+=1;
                jobs.spawn(async move {
                    let Ok(Ok(link))=timeout(TIMEOUT,tls.accept(stream)).await else{return};
                    let conn=&link.get_ref().1;
                    let modern=match conn.alpn_protocol(){Some(V2)=>true,Some(ALPN)=>false,_=>return};
                    let Some([cert])=conn.peer_certificates() else{return};
                    let id=digest(cert);
                    let _=serve(Box::new(link),id,serial,modern.then_some(profile.as_ref()),tx).await;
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
    expected: Option<&Profile>,
    tx: mpsc::Sender<router::Event>,
) -> Result<()> {
    let (mut reader, mut out) = tokio::io::split(link);
    let (send, rx) = mpsc::channel(512);
    let join = timeout(TIMEOUT, read::<Up>(&mut reader)).await??;
    let modern = expected.is_some();
    if let Some(profile) = expected
        && !matches!(&join, Up::Join { expected_desk: Some(name), members, .. }
            if name == &profile.name && members == &profile.members)
    {
        // Only an already authenticated v2 peer sees this. Never disclose
        // which desk, other devices or layout the host actually selected.
        timeout(TIMEOUT, write(&mut out, &Down::DeskMismatch)).await??;
        return Ok(());
    }
    let (abort, mut cancelled) = watch::channel(());
    tx.send(router::Event::New(
        id.clone(),
        serial,
        modern,
        send,
        abort,
        join,
    ))
    .await
    .map_err(|_| anyhow::anyhow!("desk stopped"))?;
    tokio::select! {
        biased;
        _=cancelled.changed()=>{},
        _=writer(out,rx)=>{},
        _=async{
            while let Ok(Ok(msg))=timeout(TIMEOUT,read(&mut reader)).await {
                if tx.try_send(router::Event::Frame(id.clone(),serial,Instant::now(),msg)).is_err(){break}
            }
        }=>{}
    }
    drop(reader);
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
                ensure!(!matches!(msg, Down::DeskMismatch), "desk_mismatch");
                enqueue(&tx,msg)?;
            }
        }=>r
    }
}
