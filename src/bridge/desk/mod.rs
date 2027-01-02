// SPDX-License-Identifier: GPL-3.0-or-later
//! Optional multi-computer desks. Each computer explicitly selects its own
//! membership. Only the desk host opens the Android transports.
use super::*;
use crate::{manager::digest, touchpad::Descriptor};
use std::collections::BTreeMap;
mod discovery;
mod layout;
mod net;
mod router;
mod station;
use layout::{Screen, Seam, pin, routes, seams};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Document {
    version: u8,
    selected: String,
    profiles: Vec<Profile>,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Profile {
    name: String,
    hub: String,
    address: String,
    members: BTreeSet<String>,
    screens: Vec<Screen>,
    android: BTreeMap<String, Mobile>,
    #[serde(default)]
    shared_edit: bool,
}
#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Mobile {
    address: std::net::Ipv4Addr,
    pin: String,
    #[serde(default)]
    native_buttons: bool,
}

pub(crate) fn preview_desk(
    path: &Path,
    hub: &str,
    address: &str,
    port: u16,
) -> Result<serde_json::Value> {
    let cfg = Config::load(path)?;
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            ensure!(
                crate::session::current_status().await? == Status::Unlocked,
                "session_locked"
            );
            timeout(
                Duration::from_secs(8),
                net::preview(&cfg, hub, address, port),
            )
            .await
            .context("desk_preview_failed")?
        })
}

pub(super) fn selected(cfg: &Config) -> Result<Option<Profile>> {
    let Some(dir) = cfg.source_path.as_ref().and_then(|p| p.parent()) else {
        return Ok(None);
    };
    let path = dir.join("desks.json");
    if !path.try_exists()? {
        return Ok(None);
    }
    let doc: Document = crate::phone::private_json(&path)?;
    ensure!(
        doc.version == 1 && doc.profiles.len() <= 32,
        "invalid desks"
    );
    if doc.selected.is_empty() {
        return Ok(None);
    }
    let mut matching = doc.profiles.into_iter().filter(|p| p.name == doc.selected);
    let p = matching.next().context("unknown desk")?;
    ensure!(matching.next().is_none(), "duplicate desk");
    let me = digest(&transport::load_certificate(&cfg.certificate)?);
    p.validate(cfg, &me)?;
    Ok(Some(p))
}

impl Profile {
    fn validate(&self, cfg: &Config, me: &str) -> Result<()> {
        ensure!(
            !self.name.trim().is_empty()
                && self.name.len() <= 128
                && !self.name.chars().any(char::is_control)
                && self.members.contains(me)
                && self.members.contains(&self.hub)
                && self.members.len() <= 12,
            "invalid desk membership"
        );
        for id in &self.members {
            ensure!(pin(id, 64), "invalid identity");
            if id != me {
                net::peer(cfg, id)?;
            }
        }
        let addr: std::net::SocketAddrV4 = self.address.parse()?;
        ensure!(
            addr.port() >= 1024
                && (addr.ip().is_private()
                    || addr.ip().is_loopback()
                    || (me == self.hub && addr.ip().is_unspecified())),
            "invalid desk address"
        );
        if me == self.hub {
            seams(&self.screens, &self.members)?;
            let phones: BTreeSet<_> = self
                .screens
                .iter()
                .filter(|s| s.mobile())
                .map(|s| &s.id)
                .collect();
            ensure!(
                phones == self.android.keys().collect() && phones.len() <= 8,
                "unbound mobile"
            );
            for (id, m) in &self.android {
                ensure!(
                    m.address.is_private()
                        && (pin(&m.pin, 32) || pin(&m.pin, 64))
                        && m.pin.starts_with(&id[2..]),
                    "invalid Android identity"
                );
            }
        } else {
            ensure!(self.android.is_empty(), "Android belongs to coordinator");
        }
        Ok(())
    }
}

type Displays = BTreeMap<String, desktop::LogicalOutput>;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct View {
    screens: Vec<Screen>,
    online: BTreeSet<String>,
    displays: BTreeMap<String, Displays>,
    phones: BTreeMap<String, (String, u32, u32)>,
    revision: u64,
    token: String,
    shared_edit: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
enum Up {
    Seen {
        revision: u64,
    },
    Join {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_desk: Option<String>,
        members: BTreeSet<String>,
        outputs: Displays,
        pads: Vec<Descriptor>,
    },
    Ping {
        nonce: u64,
    },
    Cross {
        revision: u64,
        session: u64,
        seam: String,
        fraction: f64,
    },
    Input {
        session: u64,
        event: InputEvent,
    },
    Ready {
        session: u64,
    },
    Arrange {
        revision: u64,
        expected: String,
        positions: Vec<[i32; 2]>,
    },
    Release,
}
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
enum Down {
    DeskMismatch,
    Saved {
        ok: bool,
    },
    View {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        keep_session: Option<u64>,
        view: View,
    },
    Pong {
        nonce: u64,
    },
    Send {
        session: u64,
        target: String,
    },
    Receive {
        session: u64,
        seam: String,
        fraction: f64,
        pads: Vec<Descriptor>,
    },
    Input {
        session: u64,
        seq: u64,
        event: InputEvent,
    },
    Local {
        landing: Option<(String, f64)>,
    },
}

fn check_input(event: &InputEvent, pads: &[Descriptor]) -> Result<()> {
    event.validate()?;
    ensure!(
        !matches!(event, InputEvent::Absolute { .. }),
        "unexpected placement"
    );
    if let InputEvent::Touchpad { device, events, .. } = event {
        pads.get(*device as usize)
            .context("unnegotiated touchpad")?
            .validate_frame(events)?;
    }
    Ok(())
}

// The router persists movement without restarting the service. Re-read that
// layout on every new connection. Changes to membership or trust still require
// an explicit stop and start instead of being activated during a reconnect.
fn resume(cfg: &Config, initial: &Profile) -> Result<Profile> {
    let next = selected(cfg)?.context("desk disabled")?;
    ensure!(
        next.hub == initial.hub
            && next.name == initial.name
            && next.members == initial.members
            && next.address == initial.address
            && next.android == initial.android
            && next.shared_edit == initial.shared_edit,
        "desk selection changed"
    );
    Ok(next)
}

pub(super) async fn run(
    cfg: &Config,
    local: &Identity,
    control: &control::Control,
    mut status: watch::Receiver<Status>,
    initial: Profile,
) -> Result<()> {
    ensure!(desktop::is_niri(), "multi-computer desks require Niri");
    let me = digest(&local.certificate);
    let mut next_lookup = Instant::now();
    let shutdown = shutdown();
    tokio::pin!(shutdown);
    loop {
        let ready = *status.borrow_and_update() == Status::Unlocked;
        control.update(|s| {
            s.config_path = cfg.source_path.clone();
            s.peer_name = initial.name.clone();
            s.connection = if ready { "connecting" } else { "paused" }.into();
            if !ready {
                s.desk_failures = 0;
                s.reason = Some("session_locked".into());
            } else if s.reason.as_deref() == Some("session_locked") {
                s.reason = None;
            }
            s.local_unlocked = ready;
            s.role = "local".into();
            s.capture_ready = false;
            s.desk = None;
            s.latency_ms = None;
            s.peer_unlocked = None;
            s.local = None;
        });
        if !ready {
            tokio::select! {_=&mut shutdown=>return Ok(()),changed=status.changed()=>{changed?;}}
            continue;
        }
        let p = resume(cfg, &initial)?;
        let connected = async {
            if me == p.hub {
                let (a, b) = tokio::io::duplex(128 * 1024);
                // Device hotplug must never stall a desk's other TLS links.
                // The scoped task set aborts the router on lock or shutdown.
                let mut tasks = tokio::task::JoinSet::new();
                let host_config = cfg.clone();
                let profile = p.clone();
                tasks.spawn(async move {
                    let host = Identity::load(&host_config.certificate, &host_config.private_key)?;
                    ensure!(
                        digest(&host.certificate) == profile.hub,
                        "desk identity changed"
                    );
                    router::run(&profile, &host_config, &host, Box::new(a)).await
                });
                tokio::select! {
                    Some(r)=tasks.join_next()=>r?,
                    r=station::run(Box::new(b),true,&p,cfg,&me,control,status.clone())=>r,
                }
            } else {
                let mut monitor = status.clone();
                let (link, modern) = tokio::select! {
                    changed=monitor.changed()=>{changed?;return Ok(())},
                    result=net::connect_or_find(&p,cfg,local,&mut next_lookup)=>result?,
                };
                if !unlocked(&status) {
                    return Ok(());
                }
                station::run(link, modern, &p, cfg, &me, control, status.clone()).await
            }
        };
        let r = tokio::select! {_=&mut shutdown=>return Ok(()),r=connected=>r};
        if let Err(e) = r {
            if e.is::<CaptureReleaseFailed>() {
                return Err(e);
            }
            let reason = match e.to_string().as_str() {
                "desk_mismatch" => "desk_mismatch",
                "stale input" => "delayed send",
                "slow desk endpoint" => "delivery failed",
                "desk input rejected" => "input validation",
                "desk sink rejected" => "input backend",
                "desk placement failed" => "screen placement",
                "desk capture ended" => "capture backend",
                "desk pad setup failed" => "touchpad setup",
                "desk activity failed" => "physical input",
                "desk route failed" => "touchpad routing",
                _ => net::failure_code(&e),
            };
            eprintln!("Desk connection interrupted ({reason}).");
            control.update(|s| {
                let was_online = s.desk.is_some();
                s.connection = "connecting".into();
                s.capture_ready = false;
                s.desk = None;
                s.role = "local".into();
                s.latency_ms = None;
                s.peer_unlocked = None;
                s.desk_failures = s.desk_failures.saturating_add(1);
                s.reason = Some(
                    match reason {
                        "input validation" | "input backend" | "screen placement"
                        | "capture backend" | "touchpad setup" | "physical input"
                        | "touchpad routing" => "desk_input_failed",
                        "delayed send" | "delivery failed" => "desk_interrupted",
                        "connection_failed" | "desk_timeout" if was_online => "desk_interrupted",
                        other => other,
                    }
                    .into(),
                );
            });
            tokio::select! {_=&mut shutdown=>return Ok(()),_=tokio::time::sleep(Duration::from_millis(900))=>{}}
        }
    }
}
