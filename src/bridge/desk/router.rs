// SPDX-License-Identifier: GPL-3.0-or-later
//! One active physical source per desk. Only the current destination may
//! request a continuation, and only through a seam it actually touches.
use super::*;
use crate::phone::DeskPhone;
use net::{Writer, enqueue};

pub(super) enum Event {
    New(String, u64, bool, Writer<Down>, watch::Sender<()>, Up),
    Frame(String, u64, Instant, Up),
    Gone(String, u64),
}
struct Computer {
    modern: bool,
    seen: u64,
    serial: u64,
    tx: Writer<Down>,
    abort: watch::Sender<()>,
    pads: Vec<Descriptor>,
    outputs: Displays,
}
struct Grant {
    source: String,
    target: String,
    session: u64,
    seq: u64,
    pending: Option<Instant>,
}
struct Router {
    profile: Profile,
    view: View,
    seams: Vec<Seam>,
    pcs: BTreeMap<String, Computer>,
    phones: BTreeMap<String, DeskPhone>,
    grant: Option<Grant>,
    counter: u64,
    path: Option<PathBuf>,
    seams_valid: bool,
}
impl Router {
    fn new(profile: Profile, phones: BTreeMap<String, DeskPhone>) -> Result<Self> {
        let seams = seams(&profile.screens, &profile.members)?;
        let view = View {
            screens: profile.screens.clone(),
            online: BTreeSet::new(),
            displays: BTreeMap::new(),
            phones: BTreeMap::new(),
            revision: 0,
            token: control::transaction_id()?,
            shared_edit: profile.shared_edit,
        };
        Ok(Self {
            profile,
            view,
            seams,
            pcs: BTreeMap::new(),
            phones,
            grant: None,
            counter: 0,
            path: None,
            seams_valid: false,
        })
    }

    fn tell(&self, id: &str, message: Down) -> Result<()> {
        enqueue(
            &self.pcs.get(id).context("offline desk member")?.tx,
            message,
        )
    }

    fn revoke(&self, id: &str, landing: Option<(String, f64)>) {
        // The teardown signal must not compete for space in the input queue.
        // Closing the stream makes the other station release held input.
        if let Some(pc) = self.pcs.get(id)
            && enqueue(&pc.tx, Down::Local { landing }).is_err()
        {
            pc.abort.send_replace(());
        }
    }

    fn release(&mut self, landing: Option<(String, f64)>) {
        if let Some(g) = self.grant.take() {
            if let Some(phone) = self.phones.get_mut(&g.target) {
                phone.stop();
            } else {
                self.revoke(&g.target, None);
            }
            self.revoke(&g.source, landing);
        }
    }

    // The connection serial, outputs and touchpad descriptors are immutable
    // while a member is present. A reconnect first removes that member.
    fn can_continue(&self, next: &View) -> bool {
        let Some(g) = &self.grant else { return false };
        if g.pending.is_some() || self.view.screens != next.screens {
            return false;
        }
        [&g.source, &g.target].into_iter().all(|id| {
            self.pcs.get(id).is_some_and(|pc| pc.modern)
                && self.view.online.contains(id)
                && next.online.contains(id)
                && self
                    .seams
                    .iter()
                    .filter(|edge| edge.iter().any(|p| &p.id == id))
                    .flatten()
                    .all(|p| self.view.online.contains(&p.id) == next.online.contains(&p.id))
        })
    }

    fn refresh(&mut self) -> Result<()> {
        let mut next = View {
            screens: self.profile.screens.clone(),
            online: BTreeSet::new(),
            displays: BTreeMap::new(),
            phones: BTreeMap::new(),
            revision: self.view.revision,
            token: self.view.token.clone(),
            shared_edit: self.profile.shared_edit,
        };
        for (id, pc) in &self.pcs {
            next.displays.insert(id.clone(), pc.outputs.clone());
            if matches_outputs(&next.screens, id, &pc.outputs) {
                next.online.insert(id.clone());
            }
        }
        for (id, phone) in &self.phones {
            let (s, w, h) = phone.info();
            next.phones.insert(id.clone(), (s.into(), w, h));
            if s == "ready" {
                next.online.insert(id.clone());
            }
        }
        // Recompute only on an actual orientation/layout change. Geometry
        // is transient; reconnecting in portrait restores the saved layout.
        if next.phones == self.view.phones && self.seams_valid {
            next.screens.clone_from(&self.view.screens);
            for (id, (state, _, _)) in &next.phones {
                if state == "reposition" {
                    next.online.remove(id);
                }
            }
        } else {
            for (id, (state, w, h)) in &mut next.phones {
                if state == "ready"
                    && !layout::rotate(&mut next.screens, &self.profile.members, id, *w > *h)
                {
                    *state = "reposition".into();
                    next.online.remove(id);
                }
            }
            self.seams = seams(&next.screens, &self.profile.members)?;
            self.seams_valid = next.phones.values().all(|(s, _, _)| s != "reposition");
        }
        if !next.online.contains(&self.profile.hub) {
            next.online.clear();
        }
        if next != self.view {
            if !self.can_continue(&next) {
                self.release(None);
            }
            next.revision += 1;
            self.view = next;
            let mut gone = Vec::new();
            for (id, pc) in &self.pcs {
                let keep_session = self
                    .grant
                    .as_ref()
                    .filter(|g| id == &g.source || id == &g.target)
                    .map(|g| g.session);
                if let Err(e) = enqueue(
                    &pc.tx,
                    Down::View {
                        view: self.view.clone(),
                        keep_session,
                    },
                ) {
                    if id == &self.profile.hub {
                        return Err(e);
                    }
                    gone.push(id.clone());
                }
            }
            // A failed remote writer must not tear down other connections.
            // Each retry strictly reduces the set (at most 12 computers).
            if !gone.is_empty() {
                for id in gone {
                    self.pcs.remove(&id);
                }
                return self.refresh();
            }
        }
        Ok(())
    }

    fn join(
        &mut self,
        id: String,
        serial: u64,
        modern: bool,
        tx: Writer<Down>,
        abort: watch::Sender<()>,
        msg: Up,
    ) -> Result<()> {
        let Up::Join {
            expected_desk,
            members,
            outputs,
            pads,
        } = msg
        else {
            return Ok(());
        };
        if (modern && expected_desk.as_ref() != Some(&self.profile.name))
            || members != self.profile.members
            || !members.contains(&id)
            || self.pcs.contains_key(&id)
            || (id == self.profile.hub) != (serial == 1)
            || pads.len() > 4
            || pads.iter().any(|d| d.validate().is_err())
            || !valid_outputs(&outputs)
        {
            return Ok(());
        }
        self.pcs.insert(
            id,
            Computer {
                modern,
                seen: 0,
                serial,
                tx,
                abort,
                pads,
                outputs,
            },
        );
        self.refresh()
    }

    fn cross(&mut self, from: &str, session: u64, seam: &str, fraction: f64) -> Result<()> {
        if !fraction.is_finite() || !(0.0..=1.0).contains(&fraction) {
            self.release(None);
            return Ok(());
        }
        let source = match &self.grant {
            None if session == 0 => from.to_owned(),
            Some(g) if g.pending.is_none() && g.target == from && session == g.session => {
                g.source.clone()
            }
            _ => {
                if session == 0 && self.pcs.contains_key(from) {
                    self.tell(from, Down::Local { landing: None })?;
                }
                return Ok(());
            }
        };
        let Some((_, to)) = routes(&self.seams, &self.view.online, from)
            .into_iter()
            .find(|(p, _)| p.edge.id == seam)
        else {
            self.release(None);
            if self.pcs.contains_key(from) {
                self.tell(from, Down::Local { landing: None })?;
            }
            return Ok(());
        };
        if to.id == source {
            self.release(Some((to.edge.id, fraction)));
            return Ok(());
        }
        if let Some(old) = self.grant.take() {
            if let Some(phone) = self.phones.get_mut(from) {
                phone.stop();
            } else {
                self.tell(&old.target, Down::Local { landing: None })?;
            }
        }
        self.counter = self
            .counter
            .checked_add(1)
            .context("desk grant exhausted")?;
        let session = self.counter;
        let pads = &self.pcs.get(&source).context("source disconnected")?.pads;
        if let Some(phone) = self.phones.get_mut(&to.id) {
            let exits = routes(&self.seams, &self.view.online, &to.id)
                .into_iter()
                .map(|(p, _)| p.edge.boundary)
                .collect();
            if !phone.start(session, pads, to.edge.boundary, fraction, exits) {
                return self.tell(&source, Down::Local { landing: None });
            }
        } else {
            self.tell(
                &to.id,
                Down::Receive {
                    session,
                    seam: to.edge.id,
                    fraction,
                    pads: pads.clone(),
                },
            )?;
        }
        self.grant = Some(Grant {
            source: source.clone(),
            target: to.id.clone(),
            session,
            seq: 0,
            pending: (!self.phones.contains_key(&to.id)).then(Instant::now),
        });
        if !self.phones.contains_key(&to.id) {
            return Ok(());
        }
        self.tell(
            &source,
            Down::Send {
                session,
                target: to.id,
            },
        )
    }

    fn phone_exit(&mut self) -> Result<()> {
        let Some(g) = &self.grant else { return Ok(()) };
        if g.pending
            .is_some_and(|at| at.elapsed() > Duration::from_millis(500))
        {
            self.release(None);
            return Ok(());
        }
        let Some((ended, along)) = self.phones.get_mut(&g.target).and_then(DeskPhone::ended) else {
            return Ok(());
        };
        let route = routes(&self.seams, &self.view.online, &g.target)
            .into_iter()
            .find_map(|(p, _)| {
                exit_fraction(p.edge.boundary, ended, along).map(|fraction| (p, fraction))
            });
        if let Some((p, fraction)) = route {
            self.cross(&p.id, g.session, &p.edge.id, fraction)?;
        } else {
            self.release(None);
        }
        Ok(())
    }

    // A remote edit can only translate complete existing devices. Membership,
    // labels, outputs, Android bindings and all other profiles remain local.
    fn arrange(
        &mut self,
        id: &str,
        revision: u64,
        expected: &str,
        positions: Vec<[i32; 2]>,
    ) -> Result<()> {
        use std::{fs::File, io::Write};
        ensure!(
            (id == self.profile.hub || self.profile.shared_edit)
                && self.view.online.contains(id)
                && revision == self.view.revision
                && expected == self.view.token
                && positions.len() == self.profile.screens.len(),
            "stale layout"
        );
        let mut screens = self.view.screens.clone();
        let mut translations = BTreeMap::new();
        for (s, [x, y]) in screens.iter_mut().zip(positions) {
            let offset = (i64::from(x) - i64::from(s.x), i64::from(y) - i64::from(s.y));
            ensure!(
                translations
                    .insert(s.id.clone(), offset)
                    .is_none_or(|old| old == offset),
                "changed monitor arrangement"
            );
            s.x = x;
            s.y = y;
        }
        let links = seams(&screens, &self.profile.members)?;
        let path = self.path.clone().context("missing desk")?;
        let parent = path.parent().context("missing folder")?;
        let folder = File::open(parent)?;
        folder.try_lock()?;
        let mut doc: Document = crate::phone::private_json(&path)?;
        ensure!(
            doc.version == 1 && doc.selected == self.profile.name,
            "desk changed"
        );
        let p = doc
            .profiles
            .iter_mut()
            .find(|d| d.name == doc.selected)
            .context("desk removed")?;
        ensure!(
            serde_json::to_vec(p)? == serde_json::to_vec(&self.profile)?,
            "desk changed"
        );
        p.screens.clone_from(&screens);
        let bytes = serde_json::to_vec_pretty(&doc)?;
        ensure!(bytes.len() <= 65536, "desk too large");
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        tmp.write_all(&bytes)?;
        tmp.as_file().sync_all()?;
        self.release(None);
        tmp.persist(path)?;
        self.profile.screens = screens;
        self.seams_valid = false;
        self.seams = links;
        let _ = folder.sync_all();
        Ok(())
    }

    fn message(&mut self, id: &str, msg: Up) -> Result<()> {
        match msg {
            Up::Arrange {
                revision,
                expected,
                positions,
            } => {
                let ok = self.arrange(id, revision, &expected, positions).is_ok();
                if ok {
                    self.refresh()?;
                }
                self.tell(id, Down::Saved { ok })?;
            }
            Up::Seen { revision } => {
                if revision == self.view.revision
                    && let Some(pc) = self.pcs.get_mut(id)
                {
                    pc.seen = revision;
                }
            }
            Up::Join { .. } => anyhow::bail!("duplicate desk join"),
            Up::Ping { nonce } => self.tell(id, Down::Pong { nonce })?,
            Up::Ready { session } => {
                if let Some(g) = &mut self.grant
                    && g.target == id
                    && g.session == session
                    && g.pending.take().is_some()
                {
                    enqueue(
                        &self.pcs[&g.source].tx,
                        Down::Send {
                            session,
                            target: g.target.clone(),
                        },
                    )?;
                }
            }
            Up::Release => {
                if self
                    .grant
                    .as_ref()
                    .is_some_and(|g| g.source == id || g.target == id || id == self.profile.hub)
                {
                    self.release(None)
                }
            }
            Up::Cross {
                revision,
                session,
                seam,
                fraction,
            } => {
                if revision == self.view.revision && self.pcs.values().all(|p| p.seen == revision) {
                    self.cross(id, session, &seam, fraction)?;
                } else if self
                    .grant
                    .as_ref()
                    .is_some_and(|g| g.session == session && g.target == id)
                {
                    // The receiver already ended this grant before sending Cross.
                    self.release(None);
                } else {
                    self.tell(id, Down::Local { landing: None })?;
                }
            }
            Up::Input { session, event } => {
                if let Some(g) = self.grant.as_mut()
                    && g.pending.is_none()
                    && id == g.source
                    && session == g.session
                {
                    check_input(&event, &self.pcs[id].pads).context("desk input rejected")?;
                    if let Some(phone) = self.phones.get_mut(&g.target) {
                        phone.input(event);
                    } else {
                        enqueue(
                            &self.pcs[&g.target].tx,
                            Down::Input {
                                session,
                                seq: g.seq,
                                event,
                            },
                        )?;
                        g.seq += 1;
                    }
                }
            }
        }
        Ok(())
    }
    fn event(&mut self, event: Event) -> Result<()> {
        match event {
            Event::New(id, serial, modern, tx, abort, msg) => {
                self.join(id, serial, modern, tx, abort, msg)?
            }
            Event::Gone(id, serial) => {
                if self.pcs.get(&id).is_some_and(|p| p.serial == serial) {
                    self.pcs.remove(&id);
                    self.refresh()?;
                }
            }
            Event::Frame(id, serial, at, msg) => {
                if self.pcs.get(&id).is_some_and(|p| p.serial == serial) {
                    if at.elapsed() >= Duration::from_millis(200) {
                        // Expire only the affected grant. In particular a delayed
                        // ping must not tear down every desktop and Android link.
                        match &msg {
                            Up::Input { session, .. }
                            | Up::Ready { session }
                            | Up::Cross { session, .. } => {
                                if *session == 0 {
                                    self.tell(&id, Down::Local { landing: None })?;
                                } else if self.grant.as_ref().is_some_and(|g| {
                                    g.session == *session && (id == g.source || id == g.target)
                                }) {
                                    self.release(None);
                                }
                                return Ok(());
                            }
                            Up::Arrange { .. } => return self.tell(&id, Down::Saved { ok: false }),
                            _ => {}
                        }
                    }
                    self.message(&id, msg)?;
                }
            }
        }
        Ok(())
    }
}

fn exit_fraction(
    edge: crate::geometry::Boundary,
    side: Option<crate::geometry::Edge>,
    along: Option<u32>,
) -> Option<f64> {
    use crate::phone::fixed;
    if Some(edge.edge) != side {
        return None;
    }
    let Some(at) = along else { return Some(0.5) };
    let (lo, hi) = (fixed(edge.start), fixed(edge.end));
    if !(lo..hi).contains(&at) && !(at == hi && hi == 1_000_000) {
        return None;
    }
    Some(f64::from(at - lo) / f64::from(hi - lo))
}
pub(super) fn valid_outputs(outputs: &Displays) -> bool {
    !outputs.is_empty()
        && outputs.len() <= 32
        && outputs.iter().all(|(k, o)| {
            !k.is_empty()
                && k.len() <= 128
                && !k.chars().any(char::is_control)
                && (1..=32768).contains(&o.width)
                && (1..=32768).contains(&o.height)
                && o.scale.is_finite()
                && o.scale > 0.
        })
}

fn matches_outputs(screens: &[Screen], id: &str, outputs: &Displays) -> bool {
    let mut offsets = BTreeSet::new();
    let mut count = 0;
    for screen in screens.iter().filter(|s| s.id == id) {
        let Some(o) = outputs.get(&screen.output) else {
            return false;
        };
        if o.width != screen.width as u32 || o.height != screen.height as u32 {
            return false;
        }
        offsets.insert((
            i64::from(screen.x) - i64::from(o.x),
            i64::from(screen.y) - i64::from(o.y),
        ));
        count += 1;
    }
    offsets.len() == 1 && count == outputs.len()
}

pub(super) async fn run(
    p: &Profile,
    cfg: &Config,
    local: &Identity,
    link: net::Link,
) -> Result<()> {
    let phones = p
        .android
        .iter()
        .map(|(id, m)| {
            Ok((
                id.clone(),
                DeskPhone::new(cfg, m.address, &m.pin, m.native_buttons)?,
            ))
        })
        .collect::<Result<_>>()?;
    let mut router = Router::new(p.clone(), phones)?;
    router.path = cfg
        .source_path
        .as_deref()
        .map(|p| p.with_file_name("desks.json"));
    let (tx, mut rx) = mpsc::channel(512);
    let listener = net::accept(p, cfg, local, tx.clone());
    let station = net::serve(link, p.hub.clone(), 1, Some(p), tx);
    tokio::pin!(listener, station);
    let mut timer = tokio::time::interval(Duration::from_millis(12));
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            res=&mut listener=>return res,
            res=&mut station=>return res,
            Some(event)=rx.recv()=>router.event(event)?,
            _=timer.tick()=>{router.refresh()?;router.phone_exit()?;}
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
