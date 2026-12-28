// SPDX-License-Identifier: GPL-3.0-or-later
//! Both transports use the same app heartbeat. No keyboard data travels over
//! the status socket. The compatibility path is explicitly selected per phone.
use super::{Device, lan::Lan};
use crate::phone_hid::{DESCRIPTORS, Report};
use crate::phone_usb::Usb;
use anyhow::{Context, Result, ensure};
use base64::prelude::*;
use std::{
    io::{ErrorKind, Read, Write},
    net::{SocketAddr, TcpStream},
    os::unix::io::AsRawFd,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

pub(super) enum Wire {
    Accessory(Box<Usb>),
    Compat(Adb),
    Network(Box<Lan>),
}
pub(super) struct Adb {
    serial: String,
    forward: String,
    socket: Option<TcpStream>,
    child: Option<Child>,
}

fn adb(serial: &str) -> Command {
    let mut c = Command::new("adb");
    c.arg("-s")
        .arg(serial)
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    c
}
fn run(mut process: Child) -> Result<Vec<u8>> {
    let deadline = Instant::now() + Duration::from_secs(2);
    while process.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            let _ = process.kill();
            let _ = process.wait();
            anyhow::bail!("adb_timeout");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let out = process.wait_with_output()?;
    ensure!(out.status.success(), "adb_unavailable");
    Ok(out.stdout)
}
impl Adb {
    fn open(serial: &str) -> Result<Self> {
        let out = run(adb(serial)
            .args(["forward", "tcp:0", "localabstract:org.niribridge.android"])
            .stdout(Stdio::piped())
            .spawn()?)?;
        let port = std::str::from_utf8(&out)?.trim().parse::<u16>()?;
        let mut link = Self {
            serial: serial.to_owned(),
            forward: format!("tcp:{port}"),
            socket: None,
            child: None,
        };
        let stream = TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], port)),
            Duration::from_millis(400),
        )?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(Duration::from_millis(4)))?;
        stream.set_write_timeout(Some(Duration::from_millis(80)))?;
        link.socket = Some(stream);
        Ok(link)
    }

    fn send(&mut self, data: serde_json::Value) -> Result<()> {
        let child = self.child.as_mut().context("adb_no_hid")?;
        ensure!(child.try_wait()?.is_none(), "adb_hid_closed");
        let pipe = child.stdin.as_mut().context("adb_no_stdin")?;
        let mut line = serde_json::to_vec(&data)?;
        line.push(b'\n');
        pipe.write_all(&line)?;
        Ok(())
    }
    fn register(&mut self) -> Result<()> {
        let child = adb(&self.serial)
            .args(["shell", "-T", "hid", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let fd = child.stdin.as_ref().unwrap().as_raw_fd();
        self.child = Some(child);
        // Bound the input queue. On backpressure close the stream, which also
        // removes the two UHID devices. Never block a release behind a writer.
        anyhow::ensure!(
            unsafe { libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK) } == 0,
            "adb_pipe"
        );
        for &(id, descriptor) in DESCRIPTORS {
            let name = if id == crate::phone_hid::KEYBOARD {
                "NiriBridge Keyboard"
            } else {
                "NiriBridge Mouse"
            };
            self.send(serde_json::json!({"command":"register","id":id,"name":name,"bus":"usb","vid":0x1209,"pid":0x4100+id,"descriptor":descriptor}))?;
        }
        Ok(())
    }
}
impl Drop for Adb {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            drop(child.stdin.take());
            let _ = run(child);
        }
        self.socket.take();
        if let Ok(child) = adb(&self.serial)
            .args(["forward", "--remove", &self.forward])
            .stdout(Stdio::null())
            .spawn()
        {
            let _ = run(child);
        }
    }
}
impl Wire {
    pub(super) fn open(d: &Device, cert: &std::path::Path, key: &std::path::Path) -> Result<Self> {
        if let Some(addr) = d.lan {
            return Ok(Self::Network(Box::new(Lan::open(
                addr,
                &d.fingerprint,
                cert,
                key,
            )?)));
        }
        if d.adb {
            // Never forward to a different wireless or USB device by default.
            ensure!(super::attached(d), "usb_disconnected");
            Ok(Self::Compat(Adb::open(&d.serial)?))
        } else {
            Ok(Self::Accessory(Box::new(Usb::open(
                d.vendor, d.product, &d.serial, true,
            )?)))
        }
    }
    pub(super) fn register(&mut self) -> Result<()> {
        match self {
            Self::Network(_) => Ok(()),
            Self::Accessory(u) => u.register(DESCRIPTORS),
            Self::Compat(a) => a.register(),
        }
    }
    pub(super) fn report(&mut self, r: &Report) -> Result<()> {
        self.report_at(r, None)
    }
    pub(super) fn report_at(&mut self, r: &Report, ack: Option<u64>) -> Result<()> {
        match self {
            Self::Network(l) => {
                let mut packet =
                    serde_json::json!({"v":1,"id":r.id,"report":BASE64_STANDARD.encode(&r.data)});
                if let Some(ack) = ack {
                    packet["ack"] = ack.into();
                }
                let mut line = serde_json::to_vec(&packet)?;
                line.push(b'\n');
                l.write(&line)
            }
            Self::Accessory(u) => u.report(r.id, &r.data),
            Self::Compat(a) => {
                a.send(serde_json::json!({"command":"report","id":r.id,"report":r.data}))
            }
        }
    }
    pub(super) fn write(&mut self, data: &[u8]) -> Result<()> {
        match self {
            Self::Network(l) => l.write(data),
            Self::Accessory(u) => u.write(data),
            Self::Compat(a) => Ok(a.socket.as_mut().unwrap().write_all(data)?),
        }
    }
    pub(super) fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        match self {
            Self::Network(l) => l.read(buf),
            Self::Accessory(u) => u.read(buf, Duration::from_millis(4)),
            Self::Compat(a) => {
                if let Some(p) = &mut a.child {
                    ensure!(p.try_wait()?.is_none(), "adb_hid_closed");
                }
                match a.socket.as_mut().unwrap().read(buf) {
                    Ok(0) => anyhow::bail!("phone_disconnected"),
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                        Ok(0)
                    }
                    r => Ok(r?),
                }
            }
        }
    }
}
