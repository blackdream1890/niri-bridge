// SPDX-License-Identifier: GPL-3.0-or-later
//! Android is an optional input destination. A profile is independent from
//! desktop pairing, and a USB permission never implies a forwarding grant.
mod lan;
mod wire;
mod worker;
use crate::{
    bridge::{Config, EdgeConfig},
    geometry::{Boundary, Edge},
    manager::digest,
    protocol::InputEvent,
    touchpad::Descriptor,
};
use anyhow::{Context, Result, ensure};
use nusb::MaybeFuture;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Write,
    os::unix::fs::MetadataExt,
    path::Path,
    time::{Duration, Instant},
};
use worker::Worker;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Device {
    vendor: u16,
    product: u16,
    serial: String,
    adb: bool,
    binding: String,
    lan: Option<std::net::Ipv4Addr>,
    fingerprint: String,
}

fn attached(d: &Device) -> bool {
    nusb::list_devices().wait().is_ok_and(|mut devices| {
        devices.any(|v| {
            v.vendor_id() == d.vendor
                && v.product_id() == d.product
                && v.serial_number() == Some(d.serial.as_str())
        })
    })
}
pub(crate) fn private_json<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file()
            && meta.uid() == unsafe { libc::geteuid() }
            && meta.mode() & 0o077 == 0
            && meta.len() <= 65536,
        "Unsafe phone settings"
    );
    Ok(serde_json::from_slice(&fs::read(path)?)?)
}
fn save_json(path: &Path, data: &impl Serialize) -> Result<()> {
    let mut f = tempfile::NamedTempFile::new_in(path.parent().context("Missing folder")?)?;
    serde_json::to_writer(&mut f, data)?;
    f.flush()?;
    f.persist(path)?;
    Ok(())
}

pub fn pair(
    path: &Path,
    adb: bool,
    lan: Option<std::net::Ipv4Addr>,
    fingerprint: Option<String>,
) -> Result<()> {
    let parent = path.parent().context("Missing configuration folder")?;
    if let Some(addr) = lan {
        ensure!(addr.is_private() && !adb, "Choose a private LAN address");
        let pin = fingerprint
            .context("Enter the phone certificate fingerprint")?
            .replace([':', ' ', '-'], "")
            .to_ascii_lowercase();
        ensure!(
            matches!(pin.len(), 32 | 64) && pin.bytes().all(|v| v.is_ascii_hexdigit()),
            "Invalid certificate fingerprint"
        );
        let d = Device {
            vendor: 0,
            product: 0,
            serial: String::new(),
            adb: false,
            binding: crate::control::transaction_id()?,
            lan: Some(addr),
            fingerprint: pin,
        };
        save_json(&parent.join("phone-device.json"), &d)?;
        println!("Phone certificate selected. Confirm the computer on your phone.");
        return Ok(());
    }
    let mut matches = nusb::list_devices().wait()?.filter(|d| {
        d.interfaces().any(|i| {
            matches!(
                (i.class(), i.subclass(), i.protocol()),
                (255, 66, 1) | (6, 1, 1)
            )
        }) || (d.vendor_id() == 0x18d1 && matches!(d.product_id(), 0x2d00 | 0x2d01))
            || d.interfaces().any(|i| i.interface_string() == Some("MTP"))
    });
    let info = matches
        .next()
        .context("Connect one USB phone with data transfer enabled")?;
    ensure!(
        matches.next().is_none(),
        "Connect only the phone you want to pair"
    );
    let serial = info
        .serial_number()
        .filter(|s| !s.is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
        .context("Phone USB identity unavailable")?;
    let d = Device {
        vendor: info.vendor_id(),
        product: info.product_id(),
        serial: serial.into(),
        adb,
        lan: None,
        fingerprint: String::new(),
        binding: crate::control::transaction_id()?,
    };
    let target = parent.join("phone-device.json");
    save_json(&target, &d)?;
    println!("USB phone selected. Confirm sharing in the Android app.");
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    version: u8,
    enabled: bool,
    selected: String,
    profiles: Vec<Profile>,
}
#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Usb,
    Relay,
}
#[derive(Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Profile {
    name: String,
    mode: Mode,
    allow_peer: bool,
    peer_fingerprint: String,
    output: String,
    edge: Edge,
    start: f64,
    end: f64,
    width: f64,
    height: f64,
    #[serde(default)]
    native_buttons: bool,
}
impl Profile {
    fn entry(&self) -> EdgeConfig {
        EdgeConfig {
            id: "android".into(),
            output: self.output.clone(),
            boundary: Boundary {
                edge: self.edge,
                start: self.start,
                end: self.end,
            },
        }
    }
    fn permits(&self, peer: &str) -> bool {
        !peer.is_empty()
            && self
                .peer_fingerprint
                .replace(':', "")
                .eq_ignore_ascii_case(peer)
    }
}
fn profile(dir: &Path) -> Result<Profile> {
    let s: Settings = private_json(&dir.join("phone.json"))?;
    ensure!(
        s.version == 1 && s.enabled && !s.selected.is_empty() && s.profiles.len() <= 64,
        "disabled"
    );
    let mut ps = s.profiles.into_iter().filter(|p| p.name == s.selected);
    let p = ps.next().context("unknown profile")?;
    ensure!(
        ps.next().is_none()
            && [p.width, p.height]
                .iter()
                .all(|x| (64.0..=8192.0).contains(x)),
        "invalid profile"
    );
    crate::bridge::validate_edges(&[p.entry()])?;
    Ok(p)
}
fn opposite(edge: Edge) -> Edge {
    match edge {
        Edge::Top => Edge::Bottom,
        Edge::Bottom => Edge::Top,
        Edge::Left => Edge::Right,
        Edge::Right => Edge::Left,
    }
}
fn conflict(p: &Profile, edges: &[EdgeConfig]) -> bool {
    edges.iter().any(|e| {
        e.output == p.output
            && e.boundary.edge == p.edge
            && e.boundary.start < p.end
            && e.boundary.end > p.start
    })
}

pub fn probe(path: &Path, seconds: u16, exercise: bool) -> Result<()> {
    let dir = path.parent().context("Missing configuration folder")?;
    let device = private_json(&dir.join("phone-device.json"))?;
    worker::probe(dir, device, &Config::load(path)?, seconds, exercise)
}

/// V6 peers explicitly advertise a route. A network address and the phone's
/// credentials always stay on the attached host.
#[derive(Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Frame {
    // The receiving desktop can redirect the *original* physical source
    // into the phone. The capture stays on that source until it returns.
    Door {
        edge: Option<Edge>,
        // The saved display span is for drawing only. The live edge above
        // becomes available only after the phone has reported readiness.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entry: Option<EdgeConfig>,
    },
    Visit {
        session: u64,
        edge: Edge,
    },
    Land {
        session: u64,
        edge: Edge,
    },
    Offer {
        ready: bool,
        width: u32,
        height: u32,
    },
    Begin {
        session: u64,
        edge: Edge,
    },
    Input {
        session: u64,
        sequence: u64,
        event: InputEvent,
    },
    End {
        session: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit: Option<Edge>,
    },
}
impl Frame {
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Offer { width, height, .. } => {
                ensure!(*width <= 32768 && *height <= 32768, "invalid phone size")
            }
            Self::Door { edge, entry } => {
                if let Some(e) = entry {
                    crate::bridge::validate_edges(std::slice::from_ref(e))?;
                    ensure!(
                        e.id == "android" && edge.is_none_or(|v| v == opposite(e.boundary.edge)),
                        "invalid phone entry"
                    );
                }
            }
            Self::Begin { session, .. }
            | Self::End { session, .. }
            | Self::Visit { session, .. }
            | Self::Land { session, .. } => {
                ensure!(*session != 0, "invalid phone session")
            }
            Self::Input { session, event, .. } => {
                ensure!(*session != 0, "invalid phone session");
                event.validate()?;
            }
        }
        Ok(())
    }
}

struct Lease {
    session: u64,
    incoming: bool,
    forward: bool,
    expected: u64,
    mapper: crate::phone_hid::Mapper,
    held: std::collections::BTreeSet<u16>,
}
impl Lease {
    fn new(session: u64, pads: &[Descriptor], native: bool) -> Self {
        let mut mapper = crate::phone_hid::Mapper::new(pads);
        mapper.native_buttons = native;
        Self {
            session,
            incoming: false,
            forward: false,
            expected: 0,
            mapper,
            held: Default::default(),
        }
    }
}
#[derive(Default)]
pub(crate) struct Hub {
    worker: Option<Worker>,
    profile: Option<Profile>,
    updated: Option<Instant>,
    output: Option<EdgeConfig>,
    published: Option<(bool, u32, u32)>,
    offered: (bool, u32, u32),
    allowed: bool,
    lease: Option<Lease>,
    pending: Vec<Frame>,
    allow_v6: bool,
    exit: bool,
    returned: Option<Edge>,
    remote_door: Option<Edge>,
    local_door: Option<Edge>,
    advertised: bool,
    peer_entry: Option<EdgeConfig>,
    snapshot: Option<(String, u32, u32, Instant)>,
}
impl Hub {
    pub fn connect(&mut self, v6: bool) {
        self.reset();
        self.allow_v6 = v6;
    }
    pub fn reset(&mut self) {
        self.stop();
        self.pending.clear();
        self.exit = false;
        self.offered = (false, 0, 0);
        self.remote_door = None;
        self.local_door = None;
        self.advertised = false;
        self.peer_entry = None;
        self.snapshot = None;
        self.returned = None;
        self.published = None;
        self.allow_v6 = false;
        self.updated = None;
    }
    pub fn entry(&self) -> Option<&EdgeConfig> {
        self.output.as_ref()
    }
    pub fn direct(&self) -> bool {
        self.worker.is_some()
    }
    pub fn local(&self) -> bool {
        self.lease.as_ref().is_some_and(|l| !l.incoming)
    }
    pub fn incoming(&self) -> bool {
        self.lease.as_ref().is_some_and(|l| l.incoming)
    }
    pub fn busy(&self) -> bool {
        self.lease.is_some()
    }
    pub fn exit_to_peer(&mut self) -> Option<Edge> {
        let returned = self.returned.take()?;
        if self.remote_door == Some(returned)
            && self.local_door != Some(returned)
            && self.allowed
            && self.allow_v6
        {
            Some(returned)
        } else {
            None
        }
    }
    pub fn door(&self) -> Option<Edge> {
        self.local_door
    }
    pub fn exited(&mut self) -> bool {
        std::mem::take(&mut self.exit)
    }
    pub fn drain(&mut self) -> Vec<Frame> {
        std::mem::take(&mut self.pending)
    }
    pub fn stop(&mut self) {
        if let Some(l) = self.lease.take() {
            if l.incoming || l.forward {
                self.pending.push(Frame::End {
                    session: l.session,
                    exit: self.returned,
                });
            }
            if let Some(w) = &self.worker {
                w.release()
            }
            self.exit = !l.incoming;
        }
    }

    // An input event can wake the coordinator just after the worker has
    // received an exit. Both paths must claim that edge before dropping the
    // lease. Explicit stops (emergency, lock, disconnect) never claim one.
    fn worker_finished(&mut self) {
        self.returned = self.worker.as_ref().and_then(Worker::returned);
        self.stop();
        if !self.exit {
            self.returned = None;
        }
    }

    /// Returns true if the capture strips need to be rebuilt.
    pub fn refresh(
        &mut self,
        cfg: &Config,
        desktop: &crate::control::Desktop,
        unlocked: bool,
        peer_ready: bool,
    ) -> bool {
        let Some(dir) = cfg.source_path.as_deref().and_then(Path::parent) else {
            return false;
        };
        let mut changed = false;
        if self
            .updated
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(350))
        {
            self.updated = Some(Instant::now());
            let next = profile(dir).ok();
            let device = next
                .as_ref()
                .filter(|p| p.mode == Mode::Usb)
                .and_then(|_| private_json::<Device>(&dir.join("phone-device.json")).ok());
            let device_changed = self.worker.as_ref().map(|w| &w.device) != device.as_ref();
            if next != self.profile || device_changed {
                self.stop();
                changed = true;
                self.profile = next;
                if device_changed {
                    self.worker = device.map(|d| Worker::spawn(dir, d, cfg));
                }
            }
            let peer = cfg
                .paired_devices
                .iter()
                .find(|p| p.certificate == cfg.peer_certificate && p.name == cfg.peer_name);
            self.allowed = self.profile.as_ref().is_some_and(|p| {
                peer.is_some_and(|x| p.permits(&x.fingerprint))
                    && (p.allow_peer || p.mode == Mode::Relay)
            });
        }
        let local = self
            .worker
            .as_ref()
            .map_or(("unpaired", 0, 0), Worker::info);
        let shared = self.allowed && self.allow_v6 && unlocked && peer_ready;
        let offer = if shared && self.worker.is_some() && local.0 == "ready" {
            (true, local.1, local.2)
        } else {
            (false, 0, 0)
        };
        if self.allow_v6 && self.published != Some(offer) {
            if offer.0 || self.published.is_some() {
                self.pending.push(Frame::Offer {
                    ready: offer.0,
                    width: offer.1,
                    height: offer.2,
                });
            }
            self.published = Some(offer);
        }
        let old = self.output.take();
        let (mut status, x, y) = match &self.profile {
            None => ("disabled", 0, 0),
            Some(p) => {
                let (status, x, y) = if p.mode == Mode::Relay {
                    let (ready, x, y) = self.offered;
                    (
                        if !self.allowed {
                            "unpaired"
                        } else if ready && shared {
                            "ready"
                        } else {
                            "offline"
                        },
                        x,
                        y,
                    )
                } else {
                    local
                };
                let valid = desktop.outputs.contains_key(&p.output) && !conflict(p, &cfg.edges);
                if valid && unlocked && status == "ready" {
                    self.output = Some(p.entry());
                }
                (
                    if !valid {
                        "conflict"
                    } else if !unlocked {
                        "locked"
                    } else {
                        status
                    },
                    x,
                    y,
                )
            }
        };
        let door = self
            .output
            .as_ref()
            .filter(|_| shared)
            .map(|e| opposite(e.boundary.edge));
        let advertise = shared && status != "conflict";
        if self.local_door != door || self.advertised != advertise || (changed && advertise) {
            self.local_door = door;
            self.advertised = advertise;
            self.snapshot = None;
            if self.allow_v6 {
                let entry = self
                    .profile
                    .as_ref()
                    .filter(|_| advertise)
                    .map(Profile::entry);
                self.pending.push(Frame::Door { edge: door, entry });
            }
        }
        if let Some(l) = &self.lease
            && ((!l.incoming && self.output.is_none())
                || (l.incoming && !offer.0)
                || (!l.forward && !self.worker.as_ref().is_some_and(Worker::active)))
        {
            if unlocked && local.0 == "ready" {
                self.worker_finished();
            } else {
                self.stop();
            }
        }
        if self.busy() {
            status = "active";
        }
        if self.snapshot.as_ref().is_none_or(|(s, w, h, t)| {
            s != status || *w != x || *h != y || t.elapsed() > Duration::from_secs(1)
        }) {
            if (status != "disabled" || self.snapshot.is_some())
                && let Ok(path) = crate::control::socket_path()
            {
                let _ = save_json(
                    &path.with_file_name("phone.json"),
                    &serde_json::json!({"status":status,"width":x,"height":y,
                        "peer_entry":self.peer_entry.as_ref().filter(|_|advertise)}),
                );
            }
            self.snapshot = Some((status.into(), x, y, Instant::now()));
        }
        changed || self.output.is_some() != old.is_some()
    }
    pub fn start(&mut self, session: u64, pads: &[Descriptor]) -> bool {
        self.start_from(session, pads, None)
    }
    pub fn start_from(&mut self, session: u64, pads: &[Descriptor], via: Option<Edge>) -> bool {
        let Some(p) = &self.profile else { return false };
        if self.output.is_none() || self.busy() {
            return false;
        }
        if via.is_some()
            && (!self.allowed
                || !self.allow_v6
                || via != self.remote_door
                || self.local_door.is_none())
        {
            return false;
        }
        self.returned = None;
        let edge = via.unwrap_or_else(|| opposite(p.edge));
        let other = if via.is_some() {
            self.local_door
        } else {
            self.remote_door
                .filter(|_| self.allowed && self.local_door.is_some())
        };
        let mut l = Lease::new(session, pads, p.native_buttons);
        if p.mode == Mode::Relay {
            if !self.allowed || !self.allow_v6 || !self.offered.0 {
                return false;
            }
            self.pending.push(Frame::Begin { session, edge });
            l.forward = true;
        } else if !self.worker.as_ref().is_some_and(|w| w.start(edge, other)) {
            return false;
        }
        self.lease = Some(l);
        true
    }
    pub fn receive(&mut self, f: Frame, free: bool, pads: &[Descriptor]) -> Result<()> {
        ensure!(self.allow_v6, "Android route requires version 6");
        f.validate()?;
        match f {
            Frame::Door { edge, entry } => {
                self.remote_door = edge;
                self.peer_entry = entry;
                self.snapshot = None;
            }
            Frame::Visit { .. } | Frame::Land { .. } => anyhow::bail!("Unexpected desktop handoff"),
            Frame::Offer {
                ready,
                width,
                height,
            } => {
                self.offered = (ready, width, height);
            }
            Frame::Begin { session, edge } => {
                let other = if self.local_door == Some(edge) {
                    self.remote_door
                } else {
                    self.local_door
                };
                if free
                    && !self.busy()
                    && self.allowed
                    && self.published.is_some_and(|o| o.0)
                    && (self.local_door == Some(edge) || self.remote_door == Some(edge))
                    && self.worker.as_ref().is_some_and(|w| w.start(edge, other))
                {
                    let mut l = Lease::new(
                        session,
                        pads,
                        self.profile.as_ref().is_some_and(|p| p.native_buttons),
                    );
                    l.incoming = true;
                    self.lease = Some(l);
                } else {
                    self.pending.push(Frame::End {
                        session,
                        exit: None,
                    });
                }
            }
            Frame::Input {
                session,
                sequence,
                event,
            } => {
                if let Some(l) = &self.lease
                    && l.incoming
                    && session == l.session
                {
                    if sequence != l.expected || !self.allowed || !free {
                        self.stop();
                        return Ok(());
                    }
                    if let InputEvent::Touchpad { device, events, .. } = &event {
                        pads.get(*device as usize)
                            .context("unnegotiated phone touchpad")?
                            .validate_frame(events)?;
                    }
                    self.input(event);
                }
            }
            Frame::End { session, exit } => {
                if self
                    .lease
                    .as_ref()
                    .is_some_and(|l| l.session == session && (l.incoming || l.forward))
                {
                    if self.local() {
                        self.returned = exit;
                    }
                    self.stop();
                    self.pending.pop();
                }
            }
        }
        Ok(())
    }
    pub fn input(&mut self, event: InputEvent) {
        let Some(l) = &mut self.lease else { return };
        if self.worker.as_ref().is_some_and(Worker::interrupted) {
            l.mapper.release();
            l.held.clear();
        }
        if let InputEvent::Key { code, pressed } = event {
            if pressed {
                l.held.insert(code);
            } else {
                l.held.remove(&code);
            }
            let key = |x, y| l.held.contains(&x) || l.held.contains(&y);
            if code == 1 && pressed && ((key(29, 97) && key(56, 100)) || key(125, 126)) {
                self.stop();
                return;
            }
        }
        let sequence = l.expected;
        l.expected = l.expected.saturating_add(1);
        if l.forward {
            self.pending.push(Frame::Input {
                session: l.session,
                sequence,
                event,
            });
        } else if !self
            .worker
            .as_ref()
            .is_some_and(|w| w.emit(l.mapper.input(&event)))
        {
            self.worker_finished();
        }
    }
}

pub(crate) fn fixed(value: f64) -> u32 {
    (value * 1_000_000.).round() as u32
}

/// A separate authenticated Android transport and pressed-state mapper per
/// device. Pair-mode settings and the desktop TLS identity are never replaced.
pub(crate) struct DeskPhone {
    hub: Hub,
    native: bool,
}
impl DeskPhone {
    pub fn new(cfg: &Config, address: std::net::Ipv4Addr, pin: &str, native: bool) -> Result<Self> {
        let dir = cfg
            .source_path
            .as_ref()
            .and_then(|p| p.parent())
            .context("missing desk directory")?;
        let id = &pin[..32];
        let mut device = Device {
            vendor: 0,
            product: 0,
            serial: String::new(),
            adb: false,
            binding: id.into(),
            lan: Some(address),
            fingerprint: pin.into(),
        };
        let mut path = dir.join(format!("mobile-{id}.json"));
        if let Ok(saved) = private_json::<Device>(&dir.join("phone-device.json"))
            && saved.lan.is_some()
            && saved.fingerprint.starts_with(id)
        {
            device.binding = saved.binding;
            if saved.fingerprint.len() > pin.len() {
                device.fingerprint = saved.fingerprint;
            }
            path = dir.join("phone-identity.json");
        }
        Ok(Self {
            hub: Hub {
                worker: Some(Worker::with_pin(path, device, cfg)),
                ..Hub::default()
            },
            native,
        })
    }
    fn worker(&self) -> &Worker {
        self.hub.worker.as_ref().expect("fixed desk transport")
    }
    pub fn info(&self) -> (&'static str, u32, u32) {
        self.worker().info()
    }
    pub fn start(
        &mut self,
        session: u64,
        pads: &[Descriptor],
        entry: Boundary,
        fraction: f64,
        exits: Vec<Boundary>,
    ) -> bool {
        let mut sides = Vec::new();
        for b in &exits {
            if !sides.contains(&b.edge) {
                sides.push(b.edge);
            }
        }
        let map = if self.worker().projected() {
            let at = fixed(entry.start + fraction * (entry.end - entry.start))
                .clamp(fixed(entry.start), fixed(entry.end) - 1);
            let spans: Vec<_> = exits
                .iter()
                .map(|b| (b.edge, fixed(b.start), fixed(b.end)))
                .collect();
            Some(serde_json::json!({"at":at,"spans":spans}))
        } else {
            if sides.len() != exits.len() {
                return false;
            }
            None
        };
        if !self.worker().start_with_exits(entry.edge, sides, map) {
            return false;
        }
        self.hub.returned = None;
        self.hub.exit = false;
        self.hub.lease = Some(Lease::new(session, pads, self.native));
        true
    }
    pub fn input(&mut self, event: InputEvent) {
        self.hub.input(event)
    }
    pub fn ended(&mut self) -> Option<(Option<Edge>, Option<u32>)> {
        if self.hub.busy() && !self.worker().active() {
            self.hub.worker_finished();
        }
        self.hub
            .exited()
            .then(|| (self.hub.returned.take(), self.worker().along()))
    }
    pub fn stop(&mut self) {
        self.hub.stop();
        self.hub.returned = None;
        self.hub.exit = false;
    }
}

#[cfg(test)]
mod route_tests {
    use super::*;
    fn laptop() -> Hub {
        let p = Profile {
            name: "home".into(),
            mode: Mode::Relay,
            allow_peer: true,
            peer_fingerprint: "bb".repeat(32),
            output: "eDP-1".into(),
            edge: Edge::Right,
            start: 0.18,
            end: 0.83,
            width: 360.,
            height: 780.,
            native_buttons: false,
        };
        Hub {
            allowed: true,
            allow_v6: true,
            offered: (true, 1272, 2800),
            output: Some(p.entry()),
            profile: Some(p),
            local_door: Some(Edge::Left),
            remote_door: Some(Edge::Top),
            ..Default::default()
        }
    }
    #[test]
    fn peer_span_is_display_only_and_expires_on_disconnect() {
        let mut hub = laptop();
        let mut e = hub.entry().unwrap().clone();
        e.output = "DP-1".into();
        e.boundary.edge = Edge::Bottom;
        assert!(
            Frame::Door {
                edge: Some(Edge::Left),
                entry: Some(e.clone())
            }
            .validate()
            .is_err()
        );
        hub.receive(
            Frame::Door {
                edge: None,
                entry: Some(e),
            },
            true,
            &[],
        )
        .unwrap();
        assert!(hub.peer_entry.is_some());
        assert!(!hub.start_from(1, &[], Some(Edge::Top)));
        hub.reset();
        assert!(hub.peer_entry.is_none());
    }
    #[test]
    fn desktop_handoff_uses_actual_entrance_and_rejects_wrong_edge() {
        let mut hub = laptop();
        assert!(!hub.start_from(3, &[], Some(Edge::Right)));
        assert!(hub.start_from(3, &[], Some(Edge::Top)));
        assert!(!hub.start(4, &[]));
        assert!(matches!(
            hub.drain().as_slice(),
            [Frame::Begin {
                session: 3,
                edge: Edge::Top
            }]
        ));
        hub.receive(
            Frame::End {
                session: 4,
                exit: None,
            },
            true,
            &[],
        )
        .unwrap();
        assert!(hub.local());
        hub.receive(
            Frame::End {
                session: 3,
                exit: Some(Edge::Top),
            },
            true,
            &[],
        )
        .unwrap();
        assert!(hub.exited());
        assert_eq!(hub.exit_to_peer(), Some(Edge::Top));
        assert_eq!(hub.exit_to_peer(), None);
    }
    #[test]
    fn emergency_exit_never_reenters_another_desktop() {
        let mut hub = laptop();
        assert!(hub.start(1, &[]));
        for code in [29, 56, 42, 1] {
            hub.input(InputEvent::Key {
                code,
                pressed: true,
            });
        }
        assert!(hub.exited());
        assert_eq!(hub.exit_to_peer(), None);
        let sent = hub.drain();
        assert_eq!(sent.len(), 5);
        assert!(matches!(sent.last(), Some(Frame::End { exit: None, .. })));
    }
    #[test]
    fn relay_requires_authenticated_explicit_grants_and_negotiated_version() {
        let mut hub = laptop();
        hub.allowed = false;
        assert!(!hub.start(1, &[]));
        hub.allowed = true;
        hub.allow_v6 = false;
        assert!(!hub.start(2, &[]));
        hub.allow_v6 = true;
        hub.offered = (false, 0, 0);
        assert!(!hub.start(3, &[]));
        let p = hub.profile.as_ref().unwrap();
        assert!(!p.permits(&"aa".repeat(32)));
        assert!(conflict(p, &[p.entry()]));
        let mut e = p.entry();
        e.boundary.start = p.end;
        assert!(!conflict(p, &[e]));
    }
}
