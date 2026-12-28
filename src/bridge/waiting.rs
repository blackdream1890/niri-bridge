// SPDX-License-Identifier: GPL-3.0-or-later
//! Keep an explicitly paired phone reachable while the desktop peer is offline.
//! Never create a second grab or a second device reader alongside the normal
//! coordinator. The desktop connection takes ownership after cleanup.
use super::*;

pub(super) async fn wait<T>(
    connection: impl Future<Output = Result<T>>,
    config: &Config,
    activity: &mut ActivityMonitor,
    mut status: watch::Receiver<Status>,
    control: &control::Control,
    ei: Option<crate::pointer::SharedEi>,
    phone: &mut crate::phone::Hub,
) -> Result<T> {
    let mut desktop = control::Desktop::read(config)?;
    let (tx, mut events) = mpsc::channel(512);
    let mut capture = None;
    let mut pads = Vec::new();
    let mut sampling = false;
    let mut generation = 0u64;
    let mut rearm = Instant::now();
    let mut entry: Option<(EdgeConfig, f64)> = None;
    let mut armed = false;
    let mut outputs_changed = false;
    tokio::pin!(connection);
    let result=async{
        loop {
            let ready=unlocked(&status);
            let changed=phone.refresh(config,&desktop,ready,false);
            if outputs_changed||changed||!ready||phone.entry().is_none()||capture.as_ref().is_some_and(CaptureTask::finished){
                outputs_changed=false;
                phone.stop();
                if capture.is_some(){stop_capture(&mut capture).await?;}
                armed=false;
            }
            if phone.exited(){
                stop_capture(&mut capture).await?;
                if let Some((e,f))=entry.take() && ready && desktop.outputs.contains_key(&e.output){
                    let sink=Hybrid::connect_with_ei(&desktop::socket_path()?,&e.output,ei.clone())?;
                    place(&mut Receiver::new(sink),&e,f)?;
                }
                rearm=Instant::now()+Duration::from_millis(180);
            }
            if ready && let Some(edge)=phone.entry() && capture.is_none() && Instant::now()>=rearm{
                generation+=1;
                capture=Some(CaptureTask::start(std::slice::from_ref(edge),generation,tx.clone()));
                armed=false;
            }
            control.update(|s|{
                s.local_unlocked=ready;
                s.role=if phone.local(){"phone"}else{"local"}.into();
                s.capture_ready=capture.is_some()&&armed;
            });
            if capture.is_some(){
                if !sampling{pads=activity.prepare_touchpads()?;sampling=true;}
                for event in activity.route_touchpads(phone.local())?{
                    if phone.local(){phone.input(event);}
                }
            }else if sampling{activity.suspend();sampling=false;}
            let delay=if capture.is_some(){16}else{250};
            tokio::select! {
                biased;
                value=&mut connection=>return value,
                changed=status.changed()=>{changed?;}
                outputs=control.next_outputs()=>if let Some(outputs)=outputs{
                    desktop.outputs=outputs;outputs_changed=true;
                    control.update(|s|s.local=Some(desktop.clone()));
                },
                cmd=control.next()=>if let Some(cmd)=cmd{
                    let reply=match cmd.request{
                        control::Request::Release{..}=>{phone.stop(); Reply::success(serde_json::json!({}))}
                        _=>Reply::failure("peer_offline"),
                    };
                    let _=cmd.reply.send(reply);
                },
                ready_event=async {
                    tokio::select! {
                        x=activity.wait_input(),if capture.is_some()=>x,
                        _=tokio::time::sleep(Duration::from_millis(delay))=>Ok(()),
                    }
                }=>{ready_event?;},
                msg=events.recv()=>{
                    let msg=msg.context("Phone capture stopped")?;
                    if msg.generation!=generation || capture.is_none(){continue}
                    match msg.event{
                        Event::Armed=>armed=true,
                        Event::Started{fraction,..}=>{
                            activity.sample()?;
                            activity.take_keyboard_events();
                            if activity.keyboard_state().is_some_and(|s|s.is_empty()) && phone.start(generation,&pads){
                                entry=phone.entry().cloned().map(|e|(e,fraction));
                            }else{
                                stop_capture(&mut capture).await?;
                                rearm=Instant::now()+Duration::from_millis(180);
                            }
                        }
                        Event::Input(e) if phone.local() && !matches!(e,InputEvent::Key{..})=>{
                            if msg.captured_at.elapsed()<Duration::from_millis(200){phone.input(e);}else{phone.stop();}
                        }
                        Event::Finished{..}=>{phone.stop(); stop_capture(&mut capture).await?;rearm=Instant::now()+Duration::from_millis(180);}
                        _=>{}
                    }
                }
            }
            if capture.is_some()&&unlocked(&status){
                activity.sample()?;
                for event in activity.take_keyboard_events().into_iter().chain(activity.take_touchpad_events()){
                    if phone.local(){phone.input(event);}
                }
            }
        }
    }.await;
    phone.stop();
    activity.suspend();
    stop_capture(&mut capture).await?;
    control.update(|s| {
        s.role = "local".into();
        s.capture_ready = false;
    });
    result
}
