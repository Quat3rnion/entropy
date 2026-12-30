use super::*;

#[cfg(test)]
mod listener_tests {
    use super::*;

    #[test]
    fn the_listener_survives_a_failing_connection_and_tells_the_operator_once() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-serve"), 1).unwrap();
        let mut queue = vec![
            Err("accept token=sk-test-abcdefghijklmnop1234567890".to_string()),
            Ok(1),
            Ok(2),
            Ok(3),
        ]
        .into_iter();
        let handled = std::sync::Mutex::new(vec![]);
        serve(
            &c.notifications,
            || queue.next(),
            |connection| {
                handled.lock().unwrap().push(connection);
                match connection {
                    1 => panic!("bad frame"),
                    2 => Err("refused".into()),
                    _ => Ok(()),
                }
            },
        );
        let mut handled = handled.into_inner().unwrap();
        handled.sort();
        assert_eq!(handled, [1, 2, 3]);
        let notes = c.notifications.list(false).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(!notes[0].body.contains("sk-test-"), "{}", notes[0].body);
    }

    #[test]
    fn a_listener_that_cannot_bind_does_not_stop_the_controller() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-unbound"), 1).unwrap();
        // A directory in the way of the socket: it cannot be removed or bound.
        std::fs::create_dir_all(c.dir.join("experiments/fleet/inbound.sock/x")).unwrap();
        let project = c.board.create_project("GPU").unwrap();
        let owner = c
            .auth
            .setup_owner("owner", "fixture-pass")
            .unwrap()
            .unwrap();
        c.experiment_fleet(
            &owner.token,
            json!({"op":"register","project":project.id,"worker":{"id":"w1","kind":"outbound","queue":"none",
                "token":"fixture-credential-private","verifiers":{"loom":"a".repeat(64)}}}),
        )
        .unwrap();
        c.start_experiment_listener().unwrap();
        let notes = c.notifications.list(false).unwrap();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert!(notes[0].body.contains("outbound"), "{}", notes[0].body);
    }
}

#[cfg(test)]
mod security_tests {
    use super::*;
    use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
    use std::io::{BufRead, Read, Write};
    use std::os::unix::net::UnixStream;

    /// The limit of a wait for something that must come.
    const TEST_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

    struct Frames(std::vec::IntoIter<Msg>);
    impl Channel for Frames {
        fn recv(&mut self) -> Result<Option<Msg>, String> {
            Ok(self.0.next())
        }
    }

    fn state(attempt: &str) -> AttemptState {
        serde_json::from_value(json!({
            "attempt":attempt,"job_digest":"d","worker":"w1","kind":"outbound","effect_key":"k",
            "phase":"unknown","started":true,"created_at":1,"updated_at":1,"last_beat":null,
            "last_beat_seq":null,"bundle_digest":null,"verifier":null,"verifier_digest":null,
            "gpu_seconds_budget":10,"gpu_seconds_used":null,"start_epoch":null,"end_epoch":null,
            "outcome":null,"exit_code":null,"error":null,"cancel_requested":null,"leases":[],
            "artifacts":[],"manifest_ref":null,"reconciled":false
        }))
        .unwrap()
    }

    fn artifact(name: &str, sha256: &str, data: &[u8]) -> Msg {
        Msg::Artifact {
            attempt: "a1".into(),
            name: name.into(),
            sha256: sha256.into(),
            bytes: data.len() as u64,
            chunk: 0,
            chunks: 1,
            data: STANDARD_NO_PAD.encode(data),
        }
    }

    fn refetch(c: &Controller, frames: Vec<Msg>) -> Result<(), String> {
        let store = Store::open(&c.dir);
        std::fs::create_dir_all(store.attempt_dir("a1")).unwrap();
        refetch_and_finalize(
            &store,
            &c.effects,
            "w1",
            "a1",
            &mut state("a1"),
            &mut Frames(frames.into_iter()),
            Instant::now() + Duration::from_secs(60),
        )
    }

    #[test]
    fn a_worker_digest_cannot_reach_a_file_outside_the_blobs() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-digest"), 1).unwrap();
        let victim = c.dir.join("victim");
        std::fs::write(&victim, "keep").unwrap();
        // blobs is <dir>/experiments/fleet/attempts/a1/blobs.
        for digest in [
            "../../../../../victim".to_string(),
            victim.display().to_string(),
        ] {
            let error = refetch(&c, vec![artifact("x", &digest, b"z")]).unwrap_err();
            assert!(error.contains("digest"), "{error}");
            assert_eq!(
                std::fs::read_to_string(&victim).unwrap(),
                "keep",
                "{digest}"
            );
        }
    }

    #[test]
    fn artifact_limits_are_enforced() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-limits"), 1).unwrap();
        let root = c.dir.join("experiments/fleet");
        let settings = registry::Settings {
            file_max_bytes: 2 * 1024 * 1024,
            artifact_max_bytes: 3 * 1024 * 1024,
            ..Default::default()
        };
        registry::save_settings(&root, &settings).unwrap();
        let one = |name: &str, size: usize| {
            let data = vec![7u8; size];
            artifact(name, &artifacts::sha256_hex(&data), &data)
        };
        let refused = |frames: Vec<Msg>, why: &str| {
            let error = refetch(&c, frames).unwrap_err();
            assert!(error.contains(why), "{why}: {error}");
        };
        refused(vec![one("big", 2 * 1024 * 1024 + 1)], "file limit");
        refused(
            vec![one("a", 2 * 1024 * 1024), one("b", 1024 * 1024 + 1)],
            "attempt limit",
        );
        refused(vec![one("report.json", 1024 * 1024 + 1)], "report.json");
        refused(
            (0..257).map(|n| one(&format!("f{n}"), 1)).collect(),
            "too many",
        );
        let mut chunked = one("c", 1);
        if let Msg::Artifact { chunks, .. } = &mut chunked {
            *chunks = 1000;
        }
        refused(vec![chunked], "chunks");
    }

    #[test]
    fn worker_text_in_the_log_is_clean_and_bounded() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-log"), 1).unwrap();
        let store = Store::open(&c.dir);
        std::fs::create_dir_all(store.attempt_dir("a1")).unwrap();
        for _ in 0..3000 {
            log_lines(
                &store,
                "a1",
                vec![format!("CAP x=a\nSTART 1\u{1b}{}", "y".repeat(5000))],
            )
            .unwrap();
        }
        let log = std::fs::read_to_string(store.attempt_dir("a1").join("worker.log")).unwrap();
        assert!(log.len() <= 1024 * 1024, "{}", log.len());
        assert!(log
            .lines()
            .all(|l| l.starts_with("CAP ") && l.len() <= 1024));
        assert!(!log.contains('\u{1b}'));
    }

    #[test]
    fn fleet_files_and_directories_are_private_from_the_start() {
        use std::os::unix::fs::PermissionsExt;
        let c = Controller::open_fixture(&Controller::scratch("fleet-modes"), 1).unwrap();
        let store = Store::open(&c.dir);
        let blob = store.blobs_dir("a1").join(artifacts::sha256_hex(b"z"));
        let mut re =
            Reassembly::create(blob.clone(), "x", &artifacts::sha256_hex(b"z"), 1, 1).unwrap();
        re.push(0, b"z").unwrap();
        re.finish().unwrap();
        log_lines(&store, "a1", vec!["START 1".into()]).unwrap();
        store.event("a1", "start", json!({})).unwrap();
        store.append_log_tail("a1", "tail", 1024).unwrap();
        let mode =
            |path: &std::path::Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        for file in [
            blob.clone(),
            store.attempt_dir("a1").join("worker.log"),
            store.events_path("a1"),
            store.log_tail_path("a1"),
        ] {
            assert_eq!(mode(&file), 0o600, "{}", file.display());
        }
        assert_eq!(mode(&store.blobs_dir("a1")), 0o700);
        assert_eq!(mode(&store.attempt_dir("a1")), 0o700);
    }

    #[test]
    fn the_owner_help_names_no_fixed_directory_and_no_token_flag() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-help"), 1).unwrap();
        let info = fleet_info(&c).unwrap().to_string();
        assert!(!info.contains("--token"), "{info}");
        assert!(!info.contains("/arboretum/entropy-fleet"), "{info}");
        assert!(!transport::scratch_root().unwrap().starts_with("/arboretum"));
    }

    fn listener(name: &str, id: &str, tcp: Option<u16>) -> Controller {
        let c = Controller::open_fixture(&Controller::scratch(name), 1).unwrap();
        let settings = registry::Settings {
            inbound_tcp: tcp.map(|port| format!("127.0.0.1:{port}")),
            ..Default::default()
        };
        registry::save_settings(&fleet_root(&c), &settings).unwrap();
        let record = registry::parse_record(&json!({"id":id,"kind":"outbound",
            "token":"fixture-credential-private"}))
        .unwrap();
        let workers = BTreeMap::from([(id.to_string(), record)]);
        registry::save(&fleet_root(&c), &workers).unwrap();
        serve_inbound(&c).unwrap();
        c
    }

    fn hello(stream: &mut UnixStream, id: &str) -> Option<String> {
        let nonce = protocol::session_nonce();
        transport::write_line(
            stream,
            &Msg::Hello {
                protocol: protocol::PROTOCOL,
                worker: id.into(),
                proof: protocol::auth_proof("fixture-credential-private", id, &nonce),
                nonce,
            },
        )
        .unwrap();
        stream.set_read_timeout(Some(TEST_WAIT)).unwrap();
        let mut line = String::new();
        std::io::BufReader::new(stream).read_line(&mut line).ok()?;
        (!line.is_empty()).then_some(line)
    }

    #[test]
    fn a_silent_connection_blocks_nobody_and_is_closed() {
        use std::os::unix::fs::PermissionsExt;
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let c = listener("sil", "silent-w", Some(port));
        let path = fleet_root(&c).join("inbound.sock");
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(fleet_root(&c))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let mut silent = transport::connect_unix(&path).unwrap();
        let start = Instant::now();
        let mut worker = transport::connect_unix(&path).unwrap();
        assert!(
            hello(&mut worker, "silent-w").is_some(),
            "the listener is blocked"
        );
        assert!(start.elapsed() < Duration::from_secs(9));
        silent.set_read_timeout(Some(TEST_WAIT)).unwrap();
        assert_eq!(silent.read(&mut [0u8; 1]).unwrap(), 0, "not closed");
        assert!(start.elapsed() < Duration::from_secs(25));
        silent.write_all(b"x").ok();
    }

    #[test]
    fn a_hello_alone_does_not_take_a_parked_dispatch() {
        let c = listener("rep", "replay-w", None);
        let (sender, receiver) = mpsc::channel();
        parked().lock().unwrap().insert("replay-w".into(), sender);
        let mut replayed = transport::connect_unix(&fleet_root(&c).join("inbound.sock")).unwrap();
        assert!(hello(&mut replayed, "replay-w").is_some());
        assert!(
            receiver.recv_timeout(Duration::from_secs(2)).is_err(),
            "a replayed greeting took the dispatch"
        );
        parked().lock().unwrap().remove("replay-w");
    }

    #[test]
    fn a_refetch_starts_from_an_empty_blob_directory() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-refill"), 1).unwrap();
        let store = Store::open(&c.dir);
        let blobs = store.blobs_dir("a1");
        std::fs::create_dir_all(&blobs).unwrap();
        for name in ["left-behind", "other.part"] {
            std::fs::write(blobs.join(name), vec![0u8; 100]).unwrap();
        }
        assert_eq!(Receiver::new(&store, "a1").unwrap().total, 200);
        refetch(&c, vec![artifact("x", &artifacts::sha256_hex(b"z"), b"z")]).unwrap();
        assert!(!blobs.join("left-behind").exists());
        assert!(!blobs.join("other.part").exists());
    }

    fn done() -> Msg {
        Msg::Done {
            attempt: "a1".into(),
            outcome: Outcome::Failed,
            exit_code: Some(1),
            gpu_seconds: 1,
            start_epoch: None,
            end_epoch: None,
            error: None,
            artifacts: vec![],
            leases: vec![],
        }
    }

    #[test]
    fn a_reconciliation_has_a_frame_count_and_a_deadline() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-bounds"), 1).unwrap();
        let mut frames: Vec<Msg> = (0..1000)
            .map(|_| Msg::Unknown { kind: "x".into() })
            .collect();
        frames.push(done());
        assert!(refetch(&c, frames).is_err(), "any number of frames");
        let store = Store::open(&c.dir);
        let late = refetch_and_finalize(
            &store,
            &c.effects,
            "w1",
            "a1",
            &mut state("a1"),
            &mut Frames(vec![done()].into_iter()),
            Instant::now() - Duration::from_secs(1),
        );
        assert!(late.is_err(), "no deadline");
    }

    #[test]
    fn failed_connections_cannot_flood_the_log() {
        let mut limiter = Limiter::default();
        let start = Instant::now();
        assert_eq!(limiter.allow(start), Some(0));
        for _ in 0..50 {
            assert_eq!(limiter.allow(start), None);
        }
        assert_eq!(limiter.allow(start + Duration::from_secs(11)), Some(50));
    }

    /// An authenticated connection of an outbound worker.
    fn sealed(
        c: &Controller,
        id: &str,
    ) -> Option<(transport::FrameReader, transport::FrameWriter)> {
        let mut stream = transport::connect_unix(&fleet_root(c).join("inbound.sock")).unwrap();
        let nonce = protocol::session_nonce();
        let token = "fixture-credential-private";
        transport::write_line(
            &mut stream,
            &Msg::Hello {
                protocol: protocol::PROTOCOL,
                worker: id.into(),
                proof: protocol::auth_proof(token, id, &nonce),
                nonce: nonce.clone(),
            },
        )
        .unwrap();
        stream.set_read_timeout(Some(TEST_WAIT)).unwrap();
        let line = transport::read_line(&mut stream).ok()??;
        let Ok(Msg::Ready { nonce: server }) = protocol::decode(&line) else {
            return None;
        };
        let keys = protocol::SessionKeys::derive(token, nonce.as_bytes(), server.as_bytes());
        Some((
            transport::FrameReader::sealed(Box::new(stream.try_clone().unwrap()), keys.clone()),
            transport::FrameWriter::sealed(Box::new(stream), keys),
        ))
    }

    fn ack(reader: &mut transport::FrameReader) -> Option<String> {
        match reader.recv() {
            Ok(Some(Msg::Ack { note })) => Some(note),
            _ => None,
        }
    }

    fn claim(attempt: &str, artifacts: Vec<ArtifactRef>) -> Msg {
        Msg::Reconcile {
            state: protocol::Reconciled {
                attempt: attempt.into(),
                phase: "terminal".into(),
                outcome: Some(Outcome::Failed),
                artifacts,
                ..Default::default()
            },
        }
    }

    /// A dispatch that takes the session of a reconnecting worker first fetches
    /// the result of an older attempt that the worker still holds.
    #[test]
    fn a_dispatch_does_not_hide_the_result_of_an_older_attempt() {
        let c = std::sync::Arc::new(listener("shadow", "shadow-w", None));
        register_worker(
            &c,
            &json!({"id":"shadow-w","kind":"outbound","queue":"/usr/bin/queue",
                "token":"fixture-credential-private","verifiers":{"loom":"a".repeat(64)}}),
        )
        .unwrap();
        let job = |id: &str| {
            json!({"id":id,"project":"p","card":"c","variant":"v","revision":"r","patch":"",
                "contract":{"worker":"shadow-w","workload":"w","baseline":"b","verifier":"loom",
                    "gpu_seconds":10,"deadline":now_epoch() + 600}})
        };
        let store = Store::open(&c.dir);
        store.save_job(&job("a1")).unwrap();
        let mut older = state("a1");
        older.worker = "shadow-w".into();
        std::fs::create_dir_all(store.attempt_dir("a1")).unwrap();
        store.save_attempt(&older).unwrap();

        let dispatched = |value: Value| {
            let c = c.clone();
            let thread = std::thread::spawn(move || dispatch(&c, &value, &mut || Ok(())));
            while !parked().lock().unwrap().contains_key("shadow-w") {
                assert!(!thread.is_finished(), "the dispatch did not park");
                std::thread::sleep(Duration::from_millis(10));
            }
            thread
        };
        let second = job("a2");
        let thread = dispatched(second.clone());
        let (mut reader, mut writer) = sealed(&c, "shadow-w").unwrap();
        writer.send(&claim("a1", vec![])).unwrap();
        assert_eq!(ack(&mut reader).as_deref(), Some("refetch"));
        writer.send(&done()).unwrap();
        let error = thread.join().unwrap().unwrap_err();
        assert!(error.contains("a1") && error.contains("again"), "{error}");
        assert!(store.load_attempt("a1").unwrap().unwrap().is_terminal());
        let unsent = store.load_attempt("a2").unwrap().unwrap();
        assert!(!unsent.started && !unsent.is_terminal(), "{}", unsent.phase);

        // The same attempt can be sent again, and now the bundle leaves.
        let thread = dispatched(second);
        let (mut reader, mut writer) = sealed(&c, "shadow-w").unwrap();
        writer
            .send(&Msg::Reconcile {
                state: Default::default(),
            })
            .unwrap();
        assert_eq!(ack(&mut reader).as_deref(), Some("done"));
        assert!(matches!(
            reader.recv(),
            Ok(Some(Msg::BundleFile { attempt, .. })) if attempt == "a2"
        ));
        drop((reader, writer));
        assert!(thread.join().unwrap().is_err());
    }

    #[test]
    fn a_terminal_claim_for_an_attempt_that_never_started_is_refused() {
        let c = listener("never", "never-w", None);
        let store = Store::open(&c.dir);
        let mut unstarted = state("a1");
        unstarted.worker = "never-w".into();
        unstarted.started = false;
        unstarted.phase = "dispatched".into();
        std::fs::create_dir_all(store.attempt_dir("a1")).unwrap();
        store.save_attempt(&unstarted).unwrap();
        let (mut reader, mut writer) = sealed(&c, "never-w").unwrap();
        writer.send(&claim("a1", vec![])).unwrap();
        assert_eq!(ack(&mut reader).as_deref(), Some("reject"));
    }

    #[test]
    fn the_first_sealed_frame_holds_a_full_reconciliation() {
        let c = listener("wide", "wide-w", None);
        let (mut reader, mut writer) = sealed(&c, "wide-w").unwrap();
        let files = (0..256)
            .map(|n| ArtifactRef {
                name: format!("{n:03}{}", "n".repeat(197)),
                sha256: "a".repeat(64),
                bytes: u64::MAX,
            })
            .collect();
        writer.send(&claim("unrecorded", files)).unwrap();
        assert_eq!(ack(&mut reader).as_deref(), Some("done"));
    }

    #[test]
    fn one_worker_cannot_hold_any_number_of_connections() {
        let c = listener("many", "many-w", None);
        let open = || {
            let (reader, mut writer) = sealed(&c, "many-w").unwrap();
            writer.send(&claim("unrecorded", vec![])).unwrap();
            (reader, writer)
        };
        let _first = open();
        let _second = open();
        let start = Instant::now();
        let mut third = open();
        assert_eq!(ack(&mut third.0), None, "a third connection is served");
        assert!(start.elapsed() < Duration::from_secs(15));
    }

    #[test]
    fn another_protocol_version_is_refused() {
        let c = listener("ver", "ver-w", None);
        let mut stream = transport::connect_unix(&fleet_root(&c).join("inbound.sock")).unwrap();
        let nonce = protocol::session_nonce();
        transport::write_line(
            &mut stream,
            &Msg::Hello {
                protocol: protocol::PROTOCOL + 1,
                worker: "ver-w".into(),
                proof: protocol::auth_proof("fixture-credential-private", "ver-w", &nonce),
                nonce,
            },
        )
        .unwrap();
        stream.set_read_timeout(Some(TEST_WAIT)).unwrap();
        let reply = transport::read_line(&mut stream).ok().flatten();
        assert!(
            !reply.is_some_and(|line| matches!(protocol::decode(&line), Ok(Msg::Ready { .. }))),
            "accepted"
        );
    }

    #[test]
    fn without_a_queue_a_started_attempt_blocks_the_next_dispatch() {
        let c = Controller::open_fixture(&Controller::scratch("fleet-overlap"), 1).unwrap();
        let project = c.board.create_project("GPU").unwrap();
        let owner = c
            .auth
            .setup_owner("owner", "fixture-pass")
            .unwrap()
            .unwrap();
        c.experiment_fleet(
            &owner.token,
            json!({"op":"register","project":project.id,"worker":{"id":"w1","kind":"outbound","queue":"none",
                "token":"fixture-credential-private","verifiers":{"loom":"a".repeat(64)}}}),
        )
        .unwrap();
        let store = Store::open(&c.dir);
        let mut running = state("a1");
        running.kind = "outbound".into();
        std::fs::create_dir_all(store.attempt_dir("a1")).unwrap();
        store.save_attempt(&running).unwrap();
        let job = json!({"id":"a2","project":"p","card":"c","variant":"v","revision":"r","patch":"",
            "contract":{"worker":"w1","workload":"w","baseline":"b","verifier":"loom",
                "gpu_seconds":1,"deadline":now_epoch() + 600}});
        let error = dispatch(&c, &job, &mut || Ok(())).unwrap_err();
        assert!(error.contains("a1"), "{error}");
    }

    #[test]
    fn registration_and_status_print_the_socket_path() {
        let c = listener(&"deep".repeat(30), "deep-w", None);
        let view = list_workers(&c).unwrap();
        assert_eq!(
            view[0]["endpoint"],
            format!("unix:{}", fleet_root(&c).join("inbound.sock").display()),
            "{view}"
        );
    }

    #[test]
    fn a_local_worker_that_stays_silent_does_not_hang_the_dispatch() {
        use std::os::unix::fs::PermissionsExt;
        let c = Controller::open_fixture(&Controller::scratch("fleet-mute"), 1).unwrap();
        let binary = c.dir.join("mute-worker");
        std::fs::write(
            &binary,
            "#!/usr/bin/env python3\nimport os, socket, sys, time\n\
             a = sys.argv\np = a[a.index('--endpoint') + 1][5:]\n\
             d = os.open(os.path.dirname(p), os.O_PATH)\ns = socket.socket(socket.AF_UNIX)\n\
             s.connect('/proc/self/fd/%d/%s' % (d, os.path.basename(p)))\ntime.sleep(60)\n",
        )
        .unwrap();
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
        register_worker(
            &c,
            &json!({"id":"mute","kind":"local","unconfined_local":true,"queue":"none",
                "token":"fixture-credential-private","binary":binary,
                "verifiers":{"loom":"a".repeat(64)}}),
        )
        .unwrap();
        let job = json!({"id":"a1","project":"p","card":"c","variant":"v","revision":"r","patch":"",
            "contract":{"worker":"mute","workload":"w","baseline":"b","verifier":"loom",
                "gpu_seconds":1,"deadline":now_epoch() + 600}});
        let dir = c.dir.clone();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let _keep = dir;
            let _ = sender.send(dispatch(&c, &job, &mut || Ok(())).map(|_| ()));
        });
        let result = receiver
            .recv_timeout(TEST_WAIT)
            .expect("the dispatch hangs on the greeting");
        assert!(result.is_err());
    }
}
