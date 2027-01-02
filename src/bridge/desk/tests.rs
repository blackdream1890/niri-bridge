// SPDX-License-Identifier: GPL-3.0-or-later
use super::*;
use crate::desktop::{LogicalOutput, Transform};
use crate::geometry::{Boundary, Edge};

#[test]
fn desk_link_failures_preserve_evidence_without_claiming_a_firewall_block() {
    use std::io::{Error, ErrorKind};
    for (kind, expected) in [
        (ErrorKind::NetworkDown, "desk_network_down"),
        (ErrorKind::NetworkUnreachable, "desk_network_down"),
        (ErrorKind::AddrNotAvailable, "desk_network_down"),
        (ErrorKind::HostUnreachable, "desk_unreachable"),
        (ErrorKind::ConnectionRefused, "desk_refused"),
        (ErrorKind::TimedOut, "desk_timeout"),
        (ErrorKind::ConnectionReset, "connection_failed"),
    ] {
        let failure = anyhow::Error::from(Error::from(kind)).context("attempt failed");
        assert_eq!(net::failure_code(&failure), expected);
        if expected != "connection_failed" {
            assert_eq!(
                crate::manager::error_code(&failure.context(expected)),
                expected
            );
        }
    }
    assert_eq!(
        net::failure_code(&anyhow::anyhow!("peer_certificate_changed")),
        "authentication_failed"
    );
}

#[tokio::test]
async fn elapsed_desk_connect_is_reported_as_a_timeout() {
    let expired = timeout(Duration::ZERO, std::future::pending::<()>())
        .await
        .unwrap_err();
    assert_eq!(net::failure_code(&expired.into()), "desk_timeout");
}

fn screen(id: &str, x: i32, y: i32, width: i32, height: i32) -> Screen {
    Screen {
        id: id.into(),
        label: "display".into(),
        output: if id.starts_with("m-") {
            "Android"
        } else {
            "eDP-1"
        }
        .into(),
        x,
        y,
        width,
        height,
    }
}
fn demo() -> Profile {
    let ids = ["a".repeat(64), "b".repeat(64), "c".repeat(64)];
    let mut screens = Vec::new();
    for (i, id) in ids.iter().enumerate() {
        screens.push(screen(id, i as i32 * 1920, 0, 1920, 1200));
    }
    Profile {
        name: "demo".into(),
        hub: ids[0].clone(),
        address: "127.0.0.1:42420".into(),
        members: ids.into_iter().collect(),
        screens,
        android: BTreeMap::new(),
        shared_edit: false,
    }
}
fn outputs() -> Displays {
    BTreeMap::from([(
        "eDP-1".into(),
        LogicalOutput {
            x: 0,
            y: 0,
            width: 1920,
            height: 1200,
            scale: 1.6,
            transform: Transform::Normal,
        },
    )])
}
fn join(r: &mut Router, serial: u64, id: &str) -> mpsc::Receiver<(Instant, Down)> {
    let (tx, rx) = mpsc::channel(100);
    r.join(
        id.into(),
        serial,
        true,
        tx,
        watch::channel(()).0,
        Up::Join {
            expected_desk: Some("demo".into()),
            members: r.profile.members.clone(),
            outputs: outputs(),
            pads: vec![],
        },
    )
    .unwrap();
    rx
}

#[test]
fn three_computers_both_mobile_sizes_rotations_and_precise_exits() {
    let p = demo();
    let phone = format!("m-{}", "a".repeat(32));
    let tablet = format!("m-{}", "b".repeat(32));
    let mut screens = p.screens.clone();
    screens.push(screen(&phone, 5760, 210, 354, 780));
    screens.push(screen(&tablet, 1920, 1200, 1200, 800));
    let links = seams(&screens, &p.members).unwrap();
    assert_eq!(links.len(), 4);
    let mut all = p.members.clone();
    all.extend([phone.clone(), tablet.clone()]);
    for [a, b] in links {
        for (from, to) in [(&a, &b), (&b, &a)] {
            assert!(
                routes(&seams(&screens, &p.members).unwrap(), &all, &from.id)
                    .iter()
                    .any(|(src, dst)| src.edge.id == from.edge.id && dst.id == to.id)
            );
        }
    }
    assert!(layout::rotate(&mut screens, &p.members, &phone, true));
    assert_eq!((screens[3].x, screens[3].y), (5760, 423));
    assert!(layout::rotate(&mut screens, &p.members, &phone, false));
    assert_eq!(&screens[..3], p.screens.as_slice());
    let mut gap = screens.clone();
    gap[3].x += 1;
    assert!(seams(&gap, &p.members).is_err());
    gap[3].x -= 2;
    assert!(seams(&gap, &p.members).is_err());
    gap[3].x += 1;
    gap[3].y = 1200;
    assert!(seams(&gap, &p.members).is_err());
    let top = Boundary {
        edge: Edge::Left,
        start: 0.,
        end: 0.4,
    };
    let bottom = Boundary {
        edge: Edge::Left,
        start: 0.6,
        end: 1.,
    };
    for at in 0..=1_000_000 {
        let first = exit_fraction(top, Some(Edge::Left), Some(at));
        let second = exit_fraction(bottom, Some(Edge::Left), Some(at));
        assert_eq!(first.is_some(), at < 400_000);
        assert_eq!(second.is_some(), at >= 600_000);
    }
    assert_eq!(
        exit_fraction(bottom, Some(Edge::Left), Some(800000)),
        Some(0.5)
    );
}

#[test]
fn desk_lease_uses_actual_exit_with_stale_input_and_ready_barriers() {
    let p = demo();
    let [a, b, c]: [String; 3] = p
        .members
        .iter()
        .cloned()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let mut r = Router::new(p, BTreeMap::new()).unwrap();
    let mut first = join(&mut r, 1, &a);
    let _second = join(&mut r, 2, &b);
    let mut third = join(&mut r, 3, &c);
    let motion = |session| Up::Input {
        session,
        event: InputEvent::Motion { dx: 5., dy: 0. },
    };
    r.cross(&a, 0, "seam0", 0.5).unwrap();
    r.message(&a, motion(1)).unwrap();
    assert_eq!(r.grant.as_ref().unwrap().seq, 0);
    r.message(&b, Up::Ready { session: 1 }).unwrap();
    r.message(&a, motion(1)).unwrap();
    assert_eq!(r.grant.as_ref().unwrap().seq, 1);
    r.cross(&b, 1, "seam1", 0.3).unwrap();
    r.message(&c, Up::Ready { session: 2 }).unwrap();
    r.message(&a, motion(1)).unwrap();
    r.message(&b, motion(2)).unwrap();
    r.event(Event::Gone(c.clone(), 99)).unwrap();
    assert_eq!(r.grant.as_ref().unwrap().seq, 0);
    r.message(&a, motion(2)).unwrap();
    assert_eq!(r.grant.as_ref().unwrap().seq, 1);
    while let Ok((_, msg)) = third.try_recv() {
        if let Down::Input { session, seq, .. } = msg {
            assert_eq!((session, seq), (2, 0));
        }
    }
    r.cross(&c, 2, "seam1", 0.2).unwrap();
    r.message(&b, Up::Ready { session: 3 }).unwrap();
    r.cross(&b, 3, "seam0", 0.87).unwrap();
    assert!(r.grant.is_none());
    assert!(
        std::iter::from_fn(|| first.try_recv().ok())
            .any(|(_, msg)| matches!(msg,Down::Local{landing:Some((_,f))} if f==0.87))
    );
    r.cross(&c, 0, "seam1", 0.2).unwrap();
    r.event(Event::Gone(b.clone(), 2)).unwrap();
    assert!(r.grant.is_none());
    assert!(!r.view.online.contains(&b));
}

#[test]
fn a_layout_edit_cannot_change_another_profile_or_add_authority() {
    let mut p = demo();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("desks.json");
    let mut saved = demo();
    saved.name = "other".into();
    let before = serde_json::to_value(&saved).unwrap();
    let doc = Document {
        version: 1,
        selected: p.name.clone(),
        profiles: vec![p.clone(), saved],
    };
    std::fs::write(&path, serde_json::to_vec(&doc).unwrap()).unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    let remote = p.screens[1].id.clone();
    let here = p.hub.clone();
    let mut r = Router::new(p.clone(), BTreeMap::new()).unwrap();
    r.path = Some(path.clone());
    let _a = join(&mut r, 1, &here);
    let _b = join(&mut r, 2, &remote);
    let rev = r.view.revision;
    let token = r.view.token.clone();
    let points = vec![[0, 0], [0, 1200], [0, 2400]];
    assert!(r.arrange(&remote, rev, &token, points.clone()).is_err());
    assert!(r.arrange(&here, rev, "old", points.clone()).is_err());
    assert!(r.arrange(&here, rev, &token, vec![[0, 0]; 3]).is_err());
    r.arrange(&here, rev, &token, points.clone()).unwrap();
    r.refresh().unwrap();
    assert!(r.arrange(&here, rev, &token, points).is_err());
    let after: Document = crate::phone::private_json(&path).unwrap();
    p.screens[1].y = 1200;
    assert_eq!(after.profiles[0].screens[1].y, p.screens[1].y);
    assert_eq!(serde_json::to_value(&after.profiles[1]).unwrap(), before);
}

#[tokio::test]
async fn three_identities_share_one_desk_over_two_independent_tls_links() -> Result<()> {
    use crate::pairing::SavedPeer;
    let temp = tempfile::tempdir()?;
    let mut cfg = Config {
        certificate: PathBuf::new(),
        private_key: PathBuf::new(),
        peer_certificate: PathBuf::new(),
        peer_name: String::new(),
        paired_devices: vec![],
        connection: Connection::Listen {
            address: "127.0.0.1:0".into(),
        },
        edges: vec![],
        activity_devices: vec![],
        native_touchpads: false,
        source_path: None,
    };
    let mut p = demo();
    let mut identities = Vec::new();
    p.members.clear();
    for (i, s) in p.screens.iter_mut().enumerate() {
        let name = format!("desk-{i}");
        let dir = temp.path().join(&name);
        crate::identity::create(&dir, &name)?;
        let cert = dir.join("identity.pem");
        let identity = Identity::load(&cert, &dir.join("identity.key.pem"))?;
        s.id = digest(&identity.certificate);
        p.members.insert(s.id.clone());
        cfg.paired_devices.push(SavedPeer {
            name,
            certificate: cert,
            fingerprint: s.id.clone(),
            edges: vec![],
            connection: cfg.connection.clone(),
        });
        identities.push(identity);
    }
    p.hub = p.screens[0].id.clone();
    p.address = TcpListener::bind("127.0.0.1:0")
        .await?
        .local_addr()?
        .to_string();
    // A monitor change/reconnect must recover the committed geometry,
    // even though the process started with a different set of positions.
    cfg.certificate = cfg.paired_devices[0].certificate.clone();
    cfg.source_path = Some(temp.path().join("config.toml"));
    let mut original = p.clone();
    for s in &mut original.screens {
        s.y += 64;
    }
    let mut file = tempfile::NamedTempFile::new_in(temp.path())?;
    serde_json::to_writer(
        &mut file,
        &Document {
            version: 1,
            selected: p.name.clone(),
            profiles: vec![p.clone()],
        },
    )?;
    file.persist(temp.path().join("desks.json"))?;
    let loaded = resume(&cfg, &original)?;
    assert_eq!(loaded.screens, p.screens);
    original.shared_edit = true;
    assert!(resume(&cfg, &original).is_err());
    let (hub, link) = tokio::io::duplex(65536);
    let task = run(&p, &cfg, &identities[0], Box::new(hub));
    let clients = async {
        let mut links: Vec<net::Link> = vec![Box::new(link)];
        for id in &identities[1..] {
            let mut tries = 0;
            let client = loop {
                match net::connect(&p, &cfg, id).await {
                    Ok((c, modern)) => {
                        assert!(modern);
                        break c;
                    }
                    Err(_) if tries < 10 => {
                        tries += 1;
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Err(e) => return Err(e),
                }
            };
            links.push(client);
        }
        // A preview uses a separate authenticated connection. It must
        // neither claim a station slot nor publish the host's bindings.
        let mut client_cfg = cfg.clone();
        client_cfg.certificate = cfg.paired_devices[1].certificate.clone();
        client_cfg.private_key = client_cfg.certificate.with_file_name("identity.key.pem");
        let preview = net::fetch(&client_cfg, &p.hub, p.address.parse()?).await?;
        let public = serde_json::to_value(preview)?;
        assert_eq!(public["name"], p.name);
        assert_eq!(public["members"].as_array().unwrap().len(), 3);
        assert_eq!(public["screens"].as_array().unwrap().len(), 3);
        assert_eq!(public.as_object().unwrap().len(), 4);
        for private in ["android", "address", "shared_edit", "private_key"] {
            assert!(public.get(private).is_none());
        }
        let mut jobs = tokio::task::JoinSet::new();
        let mut endpoints = vec![];
        for stream in links {
            let (tx, rx) = mpsc::channel(32);
            let (send, mut incoming) = mpsc::channel(32);
            jobs.spawn(net::pump(stream, rx, send));
            enqueue(
                &tx,
                Up::Join {
                    expected_desk: Some("demo".into()),
                    members: p.members.clone(),
                    outputs: outputs(),
                    pads: vec![],
                },
            )?;
            loop {
                let (_, msg) = incoming.recv().await.context("missing desktop")?;
                if matches!(msg,Down::View{view,..} if view.online.len()==endpoints.len()+1) {
                    break;
                }
            }
            endpoints.push((tx, incoming));
        }
        for (i, (tx, rx)) in endpoints.iter_mut().enumerate() {
            for _ in i + 1..3 {
                rx.recv().await.context("missing view")?;
            }
            enqueue(tx, Up::Seen { revision: 3 })?;
            enqueue(tx, Up::Ping { nonce: 12 })?;
            assert!(matches!(
                rx.recv().await,
                Some((_, Down::Pong { nonce: 12 }))
            ));
        }
        for (i, seam) in ["seam0", "seam1"].iter().enumerate() {
            enqueue(
                &endpoints[i].0,
                Up::Cross {
                    revision: 3,
                    session: i as u64,
                    seam: seam.to_string(),
                    fraction: 0.25,
                },
            )?;
            if i == 1 {
                assert!(matches!(
                    endpoints[i].1.recv().await,
                    Some((_, Down::Local { .. }))
                ));
            }
            let (_, Down::Receive { session, .. }) = endpoints[i + 1].1.recv().await.unwrap()
            else {
                panic!()
            };
            enqueue(&endpoints[i + 1].0, Up::Ready { session })?;
            assert!(
                matches!(endpoints[0].1.recv().await,Some((_,Down::Send{session:s,..})) if s==session)
            );
            enqueue(
                &endpoints[0].0,
                Up::Input {
                    session,
                    event: InputEvent::Motion { dx: 2., dy: 4. },
                },
            )?;
            assert!(matches!(
                endpoints[i + 1].1.recv().await,
                Some((_, Down::Input { seq: 0, .. }))
            ));
        }
        enqueue(&endpoints[2].0, Up::Release)?;
        assert!(matches!(
            endpoints[0].1.recv().await,
            Some((_, Down::Local { .. }))
        ));
        Ok(())
    };
    tokio::select! {r=task=>r, result=timeout(Duration::from_secs(5),clients)=>result?}
}

#[test]
fn cold_device_setup_does_not_disconnect_other_members() {
    let p = demo();
    let [a, b, c]: [String; 3] = p
        .members
        .iter()
        .cloned()
        .collect::<Vec<_>>()
        .try_into()
        .unwrap();
    let mut desk = Router::new(p, BTreeMap::new()).unwrap();
    let _a = join(&mut desk, 1, &a);
    let _b = join(&mut desk, 2, &b);
    let _c = join(&mut desk, 3, &c);
    let revision = desk.view.revision;
    desk.message(
        &a,
        Up::Cross {
            revision,
            session: 0,
            seam: "seam0".into(),
            fraction: 0.2,
        },
    )
    .unwrap();
    assert!(desk.grant.is_none());
    for id in [&a, &b, &c] {
        desk.message(id, Up::Seen { revision }).unwrap();
    }
    desk.message(
        &a,
        Up::Cross {
            revision,
            session: 0,
            seam: "seam0".into(),
            fraction: 0.2,
        },
    )
    .unwrap();
    desk.message(&b, Up::Ready { session: 1 }).unwrap();
    let past = Instant::now() - Duration::from_millis(260);
    desk.event(Event::Frame(c, 3, past, Up::Ping { nonce: 1 }))
        .unwrap();
    assert!(desk.grant.is_some());
    desk.event(Event::Frame(
        a,
        1,
        past,
        Up::Input {
            session: 1,
            event: InputEvent::Motion { dx: 3., dy: 0. },
        },
    ))
    .unwrap();
    assert!(desk.grant.is_none());
    assert_eq!(desk.view.revision, revision);
    assert_eq!(desk.pcs.len(), 3);
}

#[test]
fn a_remote_writer_failure_or_distant_departure_is_local_to_that_member() -> Result<()> {
    for (legacy, closed) in [(false, false), (true, false), (false, true)] {
        let mut p = demo();
        let d = "d".repeat(64);
        p.members.insert(d.clone());
        p.screens.push(screen(&d, 5760, 0, 1920, 1200));
        let mut r = Router::new(p, BTreeMap::new())?;
        let (a, b, c) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        let mut first = join(&mut r, 1, &a);
        let mut second = join(&mut r, 2, &b);
        let _third = join(&mut r, 3, &c);
        let fourth = join(&mut r, 4, &d);
        r.pcs.get_mut(&b).unwrap().modern = !legacy;
        r.cross(&a, 0, "seam0", 0.25)?;
        r.message(&b, Up::Ready { session: 1 })?;
        let key = |pressed| Up::Input {
            session: 1,
            event: InputEvent::Key { code: 30, pressed },
        };
        r.message(&a, key(true))?;
        if closed {
            drop(fourth);
            r.view
                .phones
                .insert("previous".into(), ("offline".into(), 0, 0));
            r.refresh()?;
        } else {
            r.event(Event::Gone(d.clone(), 4))?;
        }
        assert!(!r.view.online.contains(&d));
        if legacy {
            assert!(r.grant.is_none());
            assert!(
                std::iter::from_fn(|| first.try_recv().ok())
                    .any(|(_, m)| matches!(m, Down::Local { .. }))
            );
            continue;
        }
        assert_eq!(r.grant.as_ref().unwrap().session, 1);
        r.message(&a, key(false))?;
        assert_eq!(r.grant.as_ref().unwrap().seq, 2);
        let mut keys = Vec::new();
        let mut kept = false;
        while let Ok((_, m)) = second.try_recv() {
            match m {
                Down::View {
                    keep_session: Some(1),
                    ..
                } => kept = true,
                Down::Input {
                    session: 1,
                    seq,
                    event: InputEvent::Key { pressed, .. },
                } => keys.push((seq, pressed)),
                Down::Local { .. } => panic!("unrelated loss interrupted input"),
                _ => (),
            }
        }
        assert!(kept);
        assert_eq!(keys, [(0, true), (1, false)]);
        r.event(Event::Gone(c.clone(), 3))?;
        assert!(r.grant.is_none(), "the destination lost an actual crossing");
    }
    Ok(())
}

#[test]
fn stale_return_releases_both_ends_and_a_rediscovered_desk_must_match() -> Result<()> {
    let mut r = Router::new(demo(), BTreeMap::new())?;
    let (a, b) = ("a".repeat(64), "b".repeat(64));
    let mut first = join(&mut r, 1, &a);
    let (tx, _rx) = mpsc::channel(8);
    r.join(
        b.clone(),
        2,
        true,
        tx,
        watch::channel(()).0,
        Up::Join {
            expected_desk: Some("elsewhere".into()),
            members: r.profile.members.clone(),
            outputs: outputs(),
            pads: vec![],
        },
    )?;
    assert!(!r.pcs.contains_key(&b));
    let mut second = join(&mut r, 3, &b);
    r.cross(&a, 0, "seam0", 0.25)?;
    r.message(&b, Up::Ready { session: 1 })?;
    r.message(
        &b,
        Up::Cross {
            revision: 0,
            session: 1,
            seam: "seam0".into(),
            fraction: 0.5,
        },
    )?;
    assert!(r.grant.is_none());
    for rx in [&mut first, &mut second] {
        assert!(
            std::iter::from_fn(|| rx.try_recv().ok())
                .any(|(_, m)| matches!(m, Down::Local { landing: None }))
        );
    }
    let legacy = serde_json::to_value(Down::View {
        view: r.view,
        keep_session: None,
    })?;
    assert!(legacy.get("keep_session").is_none());
    Ok(())
}

#[test]
fn a_full_outbox_cannot_swallow_a_release_and_an_old_join_still_works() -> Result<()> {
    let mut r = Router::new(demo(), BTreeMap::new())?;
    let (a, b) = ("a".repeat(64), "b".repeat(64));
    let mut first = join(&mut r, 1, &a);
    let (tx, mut receiver) = mpsc::channel(4);
    let (abort, interrupted) = watch::channel(());
    let old_join = Up::Join {
        expected_desk: None,
        members: r.profile.members.clone(),
        outputs: outputs(),
        pads: vec![],
    };
    assert!(
        serde_json::to_value(&old_join)?
            .get("expected_desk")
            .is_none()
    );
    r.join(b.clone(), 2, false, tx, abort, old_join)?;
    assert!(r.pcs.contains_key(&b));
    r.cross(&a, 0, "seam0", 0.25)?;
    r.message(&b, Up::Ready { session: 1 })?;
    r.message(
        &a,
        Up::Input {
            session: 1,
            event: InputEvent::Key {
                code: 30,
                pressed: true,
            },
        },
    )?;
    while r.pcs[&b].tx.capacity() > 0 {
        r.tell(&b, Down::Pong { nonce: 1 })?;
    }
    r.release(None);
    assert!(r.grant.is_none());
    while receiver.try_recv().is_ok() {}
    assert!(interrupted.has_changed()?);
    assert!(
        std::iter::from_fn(|| first.try_recv().ok())
            .any(|(_, m)| matches!(m, Down::Local { landing: None }))
    );
    Ok(())
}

#[test]
fn modern_direct_join_cannot_omit_or_change_the_desk_name() -> Result<()> {
    let mut r = Router::new(demo(), BTreeMap::new())?;
    let (a, b) = ("a".repeat(64), "b".repeat(64));
    let _first = join(&mut r, 1, &a);
    for name in [None, Some("other".into())] {
        let (tx, _rx) = mpsc::channel(10);
        r.join(
            b.clone(),
            2,
            true,
            tx,
            watch::channel(()).0,
            Up::Join {
                expected_desk: name,
                members: r.profile.members.clone(),
                outputs: outputs(),
                pads: vec![],
            },
        )?;
        assert!(!r.pcs.contains_key(&b));
    }
    Ok(())
}

#[tokio::test]
async fn wrong_desk_returns_an_actionable_reason_before_any_input() -> Result<()> {
    let p = demo();
    let (server, client) = tokio::io::duplex(65536);
    let (bus, mut events) = mpsc::channel(4);
    let (tx, up) = mpsc::channel(4);
    let (down, mut received) = mpsc::channel(4);
    enqueue(
        &tx,
        Up::Join {
            expected_desk: Some("wrong".into()),
            members: p.members.clone(),
            outputs: outputs(),
            pads: vec![],
        },
    )?;
    let (server, client) = tokio::join!(
        net::serve(Box::new(server), "b".repeat(64), 2, Some(&p), bus),
        net::pump(Box::new(client), up, down)
    );
    server?;
    assert_eq!(client.unwrap_err().to_string(), "desk_mismatch");
    assert!(events.try_recv().is_err());
    assert!(received.try_recv().is_err());
    Ok(())
}
