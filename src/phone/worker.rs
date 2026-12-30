// SPDX-License-Identifier: GPL-3.0-or-later
//! The USB/phone worker is deliberately independent of the desktop event loop.
//! A missing heartbeat revokes the lease and drops queued input, even if the
//! other computer is stalled. No keyboard or pointer contents go to the log.
use super::{
    Config, Deserialize, Device, Duration, Edge, Instant, Path, Result, digest, ensure,
    private_json, save_json, wire::Wire,
};
use crate::phone_hid::{Mapper, Report};
use base64::prelude::*;
use ring::{
    rand::{SecureRandom, SystemRandom},
    signature,
};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
    thread,
};

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
struct Heartbeat {
    v: u8,
    ready: bool,
    width: u32,
    height: u32,
    rotation: u16,
    active: bool,
    exit: Option<String>,
    test: bool,
    fixture: Option<bool>,
    multi: bool,
    projection: bool,
    along: Option<u32>,
    timed: bool,
    keys: u64,
    clicks: u64,
    moves: u64,
    scrolls: u64,
    shortcuts: u64,
    seq: u64,
    #[serde(rename = "pub")]
    key: String,
    sig: String,
}
impl Heartbeat {
    fn verify(&self, nonce: &str, previous: u64) -> Result<String> {
        ensure!(
            self.v == 1
                && self.seq > previous
                && (1..=32768).contains(&self.width)
                && (1..=32768).contains(&self.height)
                && matches!(self.rotation, 0 | 90 | 180 | 270),
            "invalid phone state"
        );
        let key = BASE64_STANDARD.decode(&self.key)?;
        // X.509 SPKI, id-ecPublicKey, prime256v1 and an uncompressed public point.
        const HEADER: &[u8] = &[
            48, 89, 48, 19, 6, 7, 42, 134, 72, 206, 61, 2, 1, 6, 8, 42, 134, 72, 206, 61, 3, 1, 7,
            3, 66, 0,
        ];
        ensure!(
            key.len() == 91 && key.starts_with(HEADER),
            "unexpected phone key"
        );
        let exit = self.exit.as_deref().unwrap_or("");
        ensure!(
            matches!(exit, "" | "top" | "bottom" | "left" | "right" | "stop"),
            "unknown phone edge"
        );
        let mut signed = format!(
            "{nonce}|{}|{}|{}|{}|{}|{}|{exit}|{}",
            self.seq, self.ready, self.active, self.width, self.height, self.rotation, self.test
        );
        if let Some(fixture) = self.fixture {
            signed.push_str(if fixture { "|true" } else { "|false" });
        }
        if let Some(at) = self.along {
            ensure!(at <= 1_000_000 && self.exit.is_some(), "bad exit position");
            signed.push_str(&format!("|{at}"));
        }
        signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, &key[HEADER.len()..])
            .verify(signed.as_bytes(), &BASE64_STANDARD.decode(&self.sig)?)
            .map_err(|_| anyhow::anyhow!("invalid phone signature"))?;
        Ok(digest(&key))
    }
}

#[derive(Default)]
struct Shared {
    state: Heartbeat,
    updated: Option<Instant>,
    active: Option<Edge>,
    exits: Vec<Edge>,
    map: Option<serde_json::Value>,
    along: Option<u32>,
    returned: Option<Edge>,
    pending: VecDeque<(Instant, Report)>,
    stop: bool,
    status: &'static str,
    interrupted: bool,
}
const INPUT_AGE: Duration = Duration::from_millis(200);
fn link_timeout(timed: bool) -> Duration {
    if timed {
        Duration::from_secs(4)
    } else {
        Duration::from_millis(350)
    }
}
impl Shared {
    fn ready(&self) -> bool {
        !self.stop
            && self.state.ready
            && self
                .updated
                .is_some_and(|t| t.elapsed() < link_timeout(self.state.timed))
    }
    fn pause_if_stale(&mut self) -> bool {
        if self.state.timed && self.updated.is_some_and(|t| t.elapsed() >= INPUT_AGE) {
            self.pending.clear();
            self.interrupted = true;
            return true;
        }
        false
    }
    fn cancel(&mut self) {
        self.active = None;
        self.pending.clear();
    }
}
type Guard = Arc<Mutex<Shared>>;
pub(super) struct Worker {
    pub device: Device,
    shared: Guard,
}
impl Worker {
    pub fn spawn(dir: &Path, device: Device, cfg: &Config) -> Self {
        Self::with_pin(dir.join("phone-identity.json"), device, cfg)
    }
    pub(super) fn with_pin(pin: std::path::PathBuf, device: Device, cfg: &Config) -> Self {
        let shared = Guard::default();
        let worker = Self {
            device: device.clone(),
            shared: shared.clone(),
        };
        let cert = cfg.certificate.clone();
        let key = cfg.private_key.clone();

        thread::spawn(move || {
            while !shared.lock().unwrap().stop {
                let result = Wire::open(&device, &cert, &key).and_then(|mut wire| {
                    let r = session(&mut wire, &shared, &device, &pin);
                    for report in Mapper::default().release() {
                        let _ = wire.report(&report);
                    }
                    r
                });
                let mut s = shared.lock().unwrap();
                s.updated = None;
                s.cancel();
                s.status = match result.err().map(|e| e.to_string()).as_deref() {
                    Some("pairing") => "pairing",
                    Some("accessibility") => "accessibility",
                    Some("phone_identity_changed") => "unpaired",
                    Some("hid_unavailable") => "hid_unavailable",
                    Some("locked") => "locked",
                    _ => "offline",
                };
                drop(s);
                for _ in 0..15 {
                    if shared.lock().unwrap().stop {
                        return;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        });
        worker
    }
    pub fn info(&self) -> (&'static str, u32, u32) {
        let s = self.shared.lock().unwrap();
        (
            if s.ready() {
                "ready"
            } else if s.status.is_empty() {
                "offline"
            } else {
                s.status
            },
            s.state.width,
            s.state.height,
        )
    }
    pub fn start(&self, edge: Edge, secondary: Option<Edge>) -> bool {
        self.start_with_exits(edge, secondary.into_iter().collect(), None)
    }
    pub(super) fn projected(&self) -> bool {
        self.shared.lock().unwrap().state.projection
    }
    pub(super) fn along(&self) -> Option<u32> {
        self.shared.lock().unwrap().along
    }
    pub(super) fn start_with_exits(
        &self,
        edge: Edge,
        mut exits: Vec<Edge>,
        map: Option<serde_json::Value>,
    ) -> bool {
        let mut s = self.shared.lock().unwrap();
        if !s.ready() || s.pause_if_stale() || s.active.is_some() || s.state.exit.is_some() {
            return false;
        }
        s.returned = None;
        s.interrupted = false;
        s.map = map;
        s.along = None;
        exits.retain(|side| *side != edge);
        exits.insert(0, edge);
        s.exits = exits;
        s.active = Some(edge);
        true
    }
    pub fn returned(&self) -> Option<Edge> {
        let mut s = self.shared.lock().unwrap();
        s.returned.take().filter(|_| s.ready())
    }
    pub fn active(&self) -> bool {
        let s = self.shared.lock().unwrap();
        s.ready() && s.active.is_some()
    }
    pub fn emit(&self, reports: Vec<Report>) -> bool {
        let mut s = self.shared.lock().unwrap();
        if s.active.is_some() && s.ready() && s.pause_if_stale() {
            return true;
        }
        if !s.ready() || s.active.is_none() || s.pending.len() + reports.len() > 256 {
            s.cancel();
            return false;
        }
        for r in reports {
            s.pending.push_back((Instant::now(), r))
        }
        true
    }
    pub fn interrupted(&self) -> bool {
        let mut s = self.shared.lock().unwrap();
        std::mem::take(&mut s.interrupted)
    }
    pub fn release(&self) {
        self.shared.lock().unwrap().cancel()
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let mut s = self.shared.lock().unwrap();
        s.stop = true;
        s.cancel();
    }
}
fn session(wire: &mut Wire, shared: &Guard, d: &Device, pin: &Path) -> Result<()> {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| anyhow::anyhow!("random source unavailable"))?;
    let nonce = BASE64_STANDARD.encode(bytes);
    let mut seq = 0;
    let mut expected: Option<String> = None;
    let mut buf = [0u8; 16384];
    let mut line = Vec::new();
    let start = Instant::now();
    let mut received = start;
    let mut registered = None;
    let mut sent = None;
    let mut timed = false;
    let mut last = start - Duration::from_secs(1);
    loop {
        let requested = {
            let mut s = shared.lock().unwrap();
            if s.stop {
                return Ok(());
            }
            s.pause_if_stale();
            s.active
        };
        if seq == 0 {
            ensure!(start.elapsed() < Duration::from_secs(5), "phone timeout");
        } else {
            ensure!(
                received.elapsed() < link_timeout(timed),
                "phone heartbeat lost"
            );
        }
        if requested != sent || last.elapsed() >= Duration::from_millis(90) {
            if sent.is_some() && sent != requested {
                for r in Mapper::default().release() {
                    wire.report_at(&r, timed.then_some(seq))?;
                }
            }
            let mut message = serde_json::json!({"v":1,"active":requested.is_some(),"edge":requested.unwrap_or(Edge::Top).as_str(),"nonce":nonce});
            if timed {
                message["ack"] = seq.into();
            }
            {
                let s = shared.lock().unwrap();
                if requested.is_some()
                    && s.state.projection
                    && let Some(map) = &s.map
                {
                    message["map"] = map.clone();
                }
                if requested.is_some() && s.exits.len() > 1 && s.state.multi {
                    message["edges"] = serde_json::json!(s.exits);
                }
            }
            let mut payload = serde_json::to_vec(&message)?;
            payload.push(b'\n');
            wire.write(&payload)?;
            sent = requested;
            last = Instant::now();
        }
        let n = wire.read(&mut buf)?;
        for b in &buf[..n] {
            if *b != b'\n' {
                ensure!(line.len() < 1024, "oversize phone state");
                line.push(*b);
                continue;
            }
            let msg: serde_json::Value = serde_json::from_slice(&line)?;
            line.clear();
            if let Some(reason) = msg["pairing"].as_str() {
                if reason == "accessibility" {
                    anyhow::bail!("accessibility")
                }
                anyhow::bail!("pairing");
            }
            let mut hb: Heartbeat = serde_json::from_value(msg)?;
            hb.timed &= d.lan.is_some();
            if seq == 0 {
                timed = hb.timed;
            } else {
                ensure!(timed == hb.timed, "phone timing changed");
            }
            let key = hb.verify(&nonce, seq)?;
            if let Some(prev) = &expected {
                ensure!(&key == prev, "phone_identity_changed")
            } else {
                if pin.try_exists()? {
                    let (binding, prev): (String, String) = private_json(pin)?;
                    ensure!(
                        binding != d.binding || key == prev,
                        "phone_identity_changed"
                    );
                }
                ensure!(hb.ready, "locked");
                save_json(pin, &(&d.binding, &key))?;
                expected = Some(key);
                wire.register()
                    .map_err(|_| anyhow::anyhow!("hid_unavailable"))?;
                registered = Some(Instant::now());
            }
            seq = hb.seq;
            received = Instant::now();
            ensure!(hb.ready, "locked");
            let mut s = shared.lock().unwrap();
            s.pause_if_stale();
            if s.active.is_some()
                && (hb.exit.is_some()
                    || hb.rotation != s.state.rotation
                    || hb.width != s.state.width
                    || hb.height != s.state.height)
            {
                s.along = hb.along;
                s.returned = hb
                    .exit
                    .as_ref()
                    .and_then(|v| {
                        serde_json::from_value::<Edge>(serde_json::Value::String(v.clone())).ok()
                    })
                    .filter(|&e| s.exits.contains(&e));
                s.cancel();
            }
            s.state = hb;
            if registered.is_some_and(|t| t.elapsed() >= Duration::from_millis(350)) {
                s.updated = Some(received);
            }
        }
        for _ in 0..24 {
            let event = {
                let mut s = shared.lock().unwrap();
                if s.stop || sent.is_none() || sent != s.active || !s.ready() || !s.state.active {
                    break;
                }
                s.pending.pop_front()
            };
            let Some((time, r)) = event else { break };
            if time.elapsed() > Duration::from_millis(200) {
                shared.lock().unwrap().cancel();
                break;
            }
            wire.report_at(&r, timed.then_some(seq))?;
        }
    }
}

pub(super) fn probe(
    dir: &Path,
    d: Device,
    cfg: &Config,
    seconds: u16,
    exercise: bool,
) -> Result<()> {
    let w = Worker::spawn(dir, d.clone(), cfg);
    let start = Instant::now();
    let network = d.lan.is_some();
    let mut from = None;
    let mut last = "";
    let mut mapper = Mapper::default();
    while start.elapsed() < Duration::from_secs(seconds.into()) {
        thread::sleep(Duration::from_millis(50));
        let (status, x, y) = w.info();
        if status != last {
            println!("Phone {status} {x}x{y}");
            last = status;
        }
        if status != "ready" {
            continue;
        }
        let state = w.shared.lock().unwrap().state.clone();
        if !exercise {
            return Ok(());
        }
        if !state.test && state.fixture != Some(true) {
            w.release();
            continue;
        }
        let real = state.fixture == Some(true) && network;
        let prev = from.get_or_insert((
            state.keys,
            state.moves,
            state.scrolls,
            state.clicks,
            real,
            state.shortcuts,
        ));
        if prev.4 != real {
            break;
        }
        if !w.active() {
            w.start(Edge::Top, None);
            continue;
        }
        if !state.active {
            continue;
        }
        use crate::protocol::{Axis, InputEvent::*, ScrollSource};
        if real {
            thread::sleep(Duration::from_millis(500));
        }
        let key = if network { 30 } else { 42 };
        let mut groups = vec![vec![Motion { dx: 12., dy: 8. }]];
        if network {
            groups.push(vec![
                Button {
                    code: 272,
                    pressed: true,
                },
                Button {
                    code: 272,
                    pressed: false,
                },
            ]);
        }
        groups.push(vec![
            Key {
                code: key,
                pressed: true,
            },
            Key {
                code: key,
                pressed: false,
            },
        ]);
        if real {
            groups.push(vec![
                Key {
                    code: 29,
                    pressed: true,
                },
                Key {
                    code: 30,
                    pressed: true,
                },
                Key {
                    code: 30,
                    pressed: false,
                },
                Key {
                    code: 29,
                    pressed: false,
                },
            ]);
        }
        groups.push(vec![Scroll {
            axis: Axis::Vertical,
            amount: 15.,
            source: ScrollSource::Wheel,
        }]);
        for group in groups {
            let state = w.shared.lock().unwrap().state.clone();
            ensure!(
                state.active
                    && w.active()
                    && state.test
                    && real == (state.fixture == Some(true) && network),
                "test view left"
            );
            for event in group {
                ensure!(w.emit(mapper.input(&event)), "test interrupted");
            }
            thread::sleep(Duration::from_millis(360));
        }
        let state = w.shared.lock().unwrap().state.clone();
        let (keyboard, pointer, wheel, click) = (
            state.keys > prev.0,
            state.moves > prev.1,
            state.scrolls > prev.2,
            state.clicks > prev.3,
        );
        let shortcut = state.shortcuts > prev.5;
        w.release();
        thread::sleep(Duration::from_millis(120));
        println!(
            "Test view: actual editor={real} keyboard={keyboard} pointer={pointer} wheel={wheel} click={click} shortcut={shortcut}"
        );
        ensure!(
            keyboard && pointer && wheel && (!network || click) && (!real || shortcut),
            "Not all test inputs arrived"
        );
        return Ok(());
    }
    w.release();
    anyhow::bail!("Phone test did not complete. Check pairing, permissions and test view.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone::{Hub, Lease};

    #[test]
    fn a_slow_phone_keeps_only_its_transport_and_discards_pending_reports() {
        let mut s = Shared::default();
        s.state.ready = true;
        s.state.timed = true;
        s.updated = Some(Instant::now() - Duration::from_secs(2));
        s.active = Some(Edge::Top);
        s.pending
            .push_back((Instant::now(), Mapper::default().release().remove(0)));
        assert!(s.ready() && s.pause_if_stale() && s.pending.is_empty() && s.interrupted);
        s.state.timed = false;
        assert!(!s.ready());
        s.state.timed = true;
        s.updated = Some(Instant::now() - Duration::from_secs(5));
        assert!(!s.ready());
    }

    fn crossed(incoming: bool, edge: Edge) -> Hub {
        // The reader has just cancelled the grant on a signed exit.
        // A high-rate mouse can wake the coordinator before its next refresh.
        let worker = Worker {
            device: Device {
                vendor: 0,
                product: 0,
                serial: String::new(),
                adb: false,
                binding: String::new(),
                lan: None,
                fingerprint: String::new(),
            },
            shared: Guard::default(),
        };
        {
            let mut state = worker.shared.lock().unwrap();
            state.state.ready = true;
            state.updated = Some(Instant::now());
            state.returned = Some(edge);
        }
        let mut lease = Lease::new(1, &[], false);
        lease.incoming = incoming;
        Hub {
            worker: Some(worker),
            lease: Some(lease),
            local_door: Some(Edge::Top),
            remote_door: Some(Edge::Left),
            allowed: true,
            allow_v6: true,
            ..Default::default()
        }
    }

    #[test]
    fn motion_racing_phone_exit_preserves_its_destination() {
        let mut hub = crossed(false, Edge::Left);
        hub.input(crate::protocol::InputEvent::Motion { dx: -2., dy: 0. });
        assert!(hub.exited());
        assert_eq!(hub.exit_to_peer(), Some(Edge::Left));
        assert_eq!(hub.exit_to_peer(), None);
    }

    #[test]
    fn late_input_returns_the_edge_to_the_relay_source_once() {
        let mut hub = crossed(true, Edge::Top);
        hub.input(crate::protocol::InputEvent::Motion { dx: 0., dy: -2. });
        assert!(!hub.exited());
        assert!(matches!(
            hub.drain().as_slice(),
            [crate::phone::Frame::End {
                session: 1,
                exit: Some(Edge::Top)
            }]
        ));
        assert_eq!(hub.exit_to_peer(), None);
    }
}
