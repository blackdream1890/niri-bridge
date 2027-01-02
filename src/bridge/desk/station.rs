// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use net::{Writer, enqueue};

#[derive(Default)]
struct Seat {
    capture: Option<CaptureTask>,
    generation: u64,
    armed: bool,
    rearm: Option<Instant>,
    pending: Option<Instant>,
    sending: Option<u64>,
    receiving: Option<u64>,
    phone: bool,
    edges: Vec<EdgeConfig>,
    revision: u64,
    held: BTreeSet<u16>,
}
impl Seat {
    fn edge(&self, id: &str) -> Result<&EdgeConfig> {
        self.edges
            .iter()
            .find(|e| e.id == id)
            .context("unknown desk seam")
    }
    fn can_continue(&self, keep: Option<u64>, edges: &[EdgeConfig]) -> bool {
        keep.is_some()
            && keep == self.sending.or(self.receiving)
            && self.pending.is_none()
            && !edges.is_empty()
            && self.edges.len() == edges.len()
            && self.edges.iter().zip(edges).all(|(a, b)| {
                a.id == b.id
                    && a.output == b.output
                    && a.boundary.edge == b.boundary.edge
                    && a.boundary.start == b.boundary.start
                    && a.boundary.end == b.boundary.end
            })
    }
    fn role(&self) -> &'static str {
        if self.sending.is_some() {
            if self.phone { "phone" } else { "sending" }
        } else if self.receiving.is_some() {
            "receiving"
        } else {
            "local"
        }
    }
    async fn clear(&mut self, receiver: &mut Receiver<Hybrid>) -> Result<()> {
        if let Some(id) = self.receiving.take() {
            receiver.end(id)?;
        }
        self.sending = None;
        self.held.clear();
        self.pending = None;
        self.armed = false;
        stop_capture(&mut self.capture)
            .await
            .context("desk capture ended")?;
        self.rearm = Some(Instant::now() + Duration::from_millis(160));
        Ok(())
    }
    fn input(&mut self, tx: &Writer<Up>, event: InputEvent) -> Result<()> {
        let Some(session) = self.sending else {
            return Ok(());
        };
        if let InputEvent::Key { code, pressed } = event {
            if pressed {
                self.held.insert(code);
            } else {
                self.held.remove(&code);
            }
            if pressed && code == 1 && crate::input::emergency_modifiers(&self.held) {
                enqueue(tx, Up::Release)?;
                self.sending = None;
                self.pending = Some(Instant::now());
                return Ok(());
            }
        }
        enqueue(tx, Up::Input { session, event })
    }
}

fn sink(output: &str) -> Result<Receiver<Hybrid>> {
    Ok(Receiver::new(Hybrid::connect_with_ei(
        &desktop::socket_path()?,
        output,
        None,
    )?))
}

pub(super) async fn run(
    link: net::Link,
    modern: bool,
    p: &Profile,
    cfg: &Config,
    me: &str,
    control: &control::Control,
    mut status: watch::Receiver<Status>,
) -> Result<()> {
    let desktop = control::Desktop::read(cfg)?;
    desktop.validate()?;
    let output = desktop.outputs.keys().next().context("no output")?;
    let mut receiver = sink(output)?;
    let mut activity = ActivityMonitor::new(&cfg.activity_devices, cfg.native_touchpads)?;
    let pads = activity.prepare_touchpads()?;
    let mut peer_pads = Vec::new();
    let (tx, rx) = mpsc::channel(512);
    let (down, mut incoming) = mpsc::channel(512);
    let mut network = tokio::task::JoinSet::new();
    network.spawn(net::pump(link, rx, down));
    enqueue(
        &tx,
        Up::Join {
            expected_desk: modern.then(|| p.name.clone()),
            members: p.members.clone(),
            outputs: desktop.outputs.clone(),
            pads,
        },
    )?;
    let (events, mut captured) = mpsc::channel(512);
    let mut seat = Seat::default();
    let mut tick = tokio::time::interval(Duration::from_millis(12));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut ping = Instant::now();
    let mut nonce = 0;
    let mut online = false;
    let mut saving: Option<tokio::sync::oneshot::Sender<Reply>> = None;
    let result=async {
    loop {
        if !unlocked(&status){return Ok(())}
        if !seat.edges.is_empty() && seat.capture.is_none() && seat.rearm.is_none_or(|t|t<=Instant::now()){
            seat.generation+=1;
            seat.armed=false;
            seat.capture=Some(CaptureTask::start(&seat.edges,seat.generation,events.clone()));
        }
        control.update(|s|{
            s.role=seat.role().into();
            s.capture_ready=seat.armed;
        });
        for event in activity.route_touchpads(seat.sending.is_some()).context("desk route failed")? {seat.input(&tx,event)?;}
        tokio::select!{
            Some(r)=network.join_next()=>return r?,
            changed=status.changed()=>{changed?;}
            Some(outputs)=control.next_outputs()=>if desktop.outputs!=outputs{return Ok(())},
            Some(cmd)=control.next()=>{
                if let control::Request::ArrangeDesk{revision,expected,positions,..}=cmd.request {
                    if saving.is_some() || seat.revision!=revision {
                        let _=cmd.reply.send(Reply::failure("settings_conflict"));
                    }else{
                        enqueue(&tx,Up::Arrange{revision,expected,positions})?;
                        saving=Some(cmd.reply);
                    }
                    continue
                }
                let reply=if matches!(cmd.request,control::Request::Release{..}){
                    seat.clear(&mut receiver).await?;
                    enqueue(&tx,Up::Release)?;
                    Reply::success(serde_json::json!({}))
                }else{Reply::failure("settings_busy")};
                let _=cmd.reply.send(reply);
            }
            ready=async{tokio::select!{v=activity.wait_input()=>v,_=tick.tick()=>Ok(())}}=>{
                ready?;
                receiver.poll()?;
                if online {
                    let physical=activity.sample().context("desk activity failed")?;
                    if physical && seat.receiving.is_some() {
                        seat.clear(&mut receiver).await?;
                        enqueue(&tx,Up::Release)?;
                    }
                    for event in activity.take_keyboard_events().into_iter().chain(activity.take_touchpad_events()){
                        seat.input(&tx,event)?;
                    }
                }
                if seat.pending.is_some_and(|t|t.elapsed()>Duration::from_millis(500)) ||
                    (seat.capture.as_ref().is_some_and(CaptureTask::finished)&&captured.is_empty()){
                    seat.clear(&mut receiver).await?;
                    enqueue(&tx,Up::Release)?;
                }
                if ping.elapsed()>Duration::from_millis(250){
                    nonce+=1; ping=Instant::now();
                    enqueue(&tx,Up::Ping{nonce})?;
                }
            }
            Some(ev)=captured.recv()=>{
                if seat.generation!=ev.generation || seat.capture.is_none(){continue}
                match ev.event{
                    Event::Armed=>seat.armed=true,
                    Event::Ready=>{},
                    Event::Finished{..}=>{
                        seat.clear(&mut receiver).await?;
                        enqueue(&tx,Up::Release)?;
                    }
                    Event::Started{edge,fraction}=>{
                        let entry=seat.edges.get(edge).context("bad capture index")?.clone();
                        let physical=activity.sample().context("desk activity failed")?;
                        let held=activity.keyboard_state().unwrap_or_default();
                        activity.take_keyboard_events();
                        if !held.is_empty() || seat.pending.is_some() || seat.sending.is_some() || (physical && seat.receiving.is_some()){
                            seat.clear(&mut receiver).await?;
                            enqueue(&tx,Up::Release)?;
                            continue
                        }
                        let session=seat.receiving.take().unwrap_or(0);
                        if session!=0 {
                            receiver.end(session)?;
                            seat.clear(&mut receiver).await?;
                            place(&mut receiver,&entry,fraction)?;
                        }
                        seat.pending=Some(Instant::now());
                        enqueue(&tx,Up::Cross{revision:seat.revision,session,seam:entry.id,fraction})?;
                    }
                    Event::Input(event)=>{
                        if seat.sending.is_none() || (matches!(event,InputEvent::Key{..}) && activity.keyboard_state().is_some()){continue}
                        if ev.captured_at.elapsed()>=Duration::from_millis(200){
                            seat.clear(&mut receiver).await?;
                            enqueue(&tx,Up::Release)?;
                        }else{seat.input(&tx,event)?;}
                    }
                }
            }
            Some((at,msg))=incoming.recv()=>{
                // An overdue control grant or input is discarded locally;
                // the following status/heartbeat is still useful.
                if at.elapsed()>=Duration::from_millis(200)
                    && matches!(msg,Down::Input{..}|Down::Receive{..}|Down::Send{..}) {
                    seat.clear(&mut receiver).await?;
                    enqueue(&tx,Up::Release)?;
                    continue
                }
                match msg {
                    Down::DeskMismatch=>anyhow::bail!("desk_mismatch"),
                    Down::View{view,keep_session}=>{
                        // A preview is consent for a specific set of devices.
                        // A late host-side edit may not silently add a receiver.
                        if modern {
                            let receivers = |screens:&[Screen]| screens.iter().filter(|s|s.mobile())
                                .map(|s|s.id.clone()).collect::<BTreeSet<_>>();
                            ensure!(receivers(&view.screens)==receivers(&p.screens), "desk_mismatch");
                        }
                        let links=seams(&view.screens,&p.members)?;
                        ensure!(view.online.iter().all(|id|view.screens.iter().any(|s|&s.id==id))
                            && view.displays.get(me)==Some(&desktop.outputs) && view.revision>seat.revision,"invalid desk state");
                        let edges: Vec<_>=routes(&links,&view.online,me).into_iter().map(|(port,_)|port.edge).collect();
                        if !seat.can_continue(keep_session,&edges) {
                            seat.clear(&mut receiver).await?;
                            if keep_session.is_some() {enqueue(&tx,Up::Release)?;}
                        }
                        seat.revision=view.revision;
                        enqueue(&tx,Up::Seen{revision:seat.revision})?;
                        seat.edges=edges;
                        online= !seat.edges.is_empty();
                        if !online{activity.suspend();}
                        let mut local=desktop.clone();
                        local.edges=seat.edges.clone();
                        control.update(|s|{
                            s.desk=serde_json::to_value(&view).ok();
                            s.local=Some(local);
                            s.connection=if online{"connected"}else{"waiting"}.into();
                            s.peer_unlocked=Some(online);
                            s.desk_failures=0;
                            s.reason=None;
                        });
                    }
                    Down::Saved{ok}=>if let Some(reply)=saving.take(){
                        let _=reply.send(if ok{Reply::success(serde_json::json!({}))}else{Reply::failure("settings_conflict")});
                    },
                    Down::Pong{nonce:n}=>if n==nonce{
                        control.update(|s|s.latency_ms=Some(ping.elapsed().as_secs_f64()*1000.));
                    }
                    Down::Local{landing}=>{
                        let returning=seat.sending.is_some();
                        seat.clear(&mut receiver).await?;
                        if returning && let Some((id,fraction))=landing{
                            place(&mut receiver,seat.edge(&id)?,fraction)?;
                        }
                    }
                    Down::Send{session,target}=>{
                        if (seat.pending.is_none() && seat.sending.is_none()) || seat.capture.is_none(){
                            enqueue(&tx,Up::Release)?;
                            continue
                        }
                        seat.pending=None;
                        seat.sending=Some(session);
                        seat.phone=target.starts_with("m-");
                        seat.held.clear();
                        activity.resnapshot_touchpads();
                    }
                    Down::Receive{session,seam,fraction,pads}=>{
                        if seat.pending.is_some() || seat.sending.is_some() || seat.receiving.is_some() || activity.sample().context("desk activity failed")? {
                            seat.clear(&mut receiver).await?;
                            enqueue(&tx,Up::Release)?;
                            continue
                        }
                        ensure!(pads.len()<=4,"too many touchpads");
                        for pad in &pads{pad.validate()?;}
                        let edge=seat.edge(&seam)?;
                        if pads!=peer_pads {
                            receiver=tokio::task::block_in_place(|| -> Result<_>{
                                let mut fresh=sink(&edge.output)?;
                                fresh.configure_touchpads(&pads).context("desk pad setup failed")?;
                                Ok(fresh)
                            })?;
                            if !unlocked(&status) {return Ok(())}
                            peer_pads=pads;
                        }
                        place(&mut receiver,edge,fraction).context("desk placement failed")?;
                        ensure!(receiver.begin(session)?,"busy receiver");
                        seat.receiving=Some(session);
                        enqueue(&tx,Up::Ready{session})?;
                    }
                    Down::Input{session,seq,event}=>if seat.receiving==Some(session){
                        check_input(&event,&peer_pads)?;
                        receiver.input(session,seq,&event).context("desk sink rejected")?;
                    }
                }
            }
        }
    }}.await;
    seat.clear(&mut receiver).await?;
    result
}
