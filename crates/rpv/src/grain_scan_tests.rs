use super::*;
use std::sync::atomic::AtomicUsize;

fn folder() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let path = std::env::temp_dir().join(format!(
        "rpv-grain-test-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&path).unwrap();
    path
}
#[test]
fn cache_recovers_from_truncation_corruption_old_versions_and_changed_files() {
    let root = folder();
    let file = root.join("video");
    fs::write(&file, b"video").unwrap();
    let cache = Cache::new(root.join("cache"));
    let key = identity(&file).unwrap();
    let model = grain::empty();
    assert!(cache.load(&key).is_none());
    cache
        .save(&key, &model, None, Content::Unknown, &[0.0; 8])
        .unwrap();
    assert_eq!(
        grain::encode(&cache.load(&key).unwrap().0),
        grain::encode(&model)
    );
    let good = fs::read(cache.path(&key)).unwrap();
    for bad in [
        b"broken".to_vec(),
        good[..good.len() - 1].to_vec(),
        {
            let mut b = good.clone();
            b[4] ^= 1;
            b
        },
        {
            let mut b = good.clone();
            b[30] ^= 1;
            b
        },
    ] {
        fs::write(cache.path(&key), bad).unwrap();
        assert!(cache.load(&key).is_none());
        cache
            .save(&key, &model, None, Content::Unknown, &[0.0; 8])
            .unwrap();
        assert!(cache.load(&key).is_some());
    }
    let other = root.join("other");
    fs::write(&other, b"video").unwrap();
    assert_ne!(identity(&other).unwrap(), key);
    let times =
        fs::FileTimes::new().set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(123));
    File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_times(times)
        .unwrap();
    assert_ne!(identity(&file).unwrap(), key);
    fs::write(&file, b"changed size").unwrap();
    assert_ne!(identity(&file).unwrap(), key);
    assert!(cache.load(&identity(&file).unwrap()).is_none());
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn cache_round_trips_the_master_measurement_and_ignores_old_or_truncated_entries() {
    let root = folder();
    let cache = Cache::new(root.clone());
    let key = [5; 16];
    for high_db in [None, Some(-20.1), Some(-11.3)] {
        cache
            .save(&key, &grain::empty(), high_db, Content::Unknown, &[0.0; 8])
            .unwrap();
        let (model, loaded, _, _) = cache.load(&key).unwrap();
        assert_eq!(loaded, high_db);
        assert_eq!(grain::encode(&model), grain::encode(&grain::empty()));
    }
    assert!(is_upscaled(Some(-20.1)) && is_upscaled(Some(-19.5)));
    assert!(!is_upscaled(Some(-13.7)) && !is_upscaled(Some(-11.5)) && !is_upscaled(None));
    let good = fs::read(cache.path(&key)).unwrap();
    // Truncated at every length: never a panic, never a value.
    for len in 0..good.len() {
        fs::write(cache.path(&key), &good[..len]).unwrap();
        assert!(cache.load(&key).is_none(), "length {len}");
    }
    // An entry of the previous format: magic version 1, grain model payload only.
    let payload = grain::encode(&grain::empty());
    let mut old = b"RPVC\x01".to_vec();
    old.extend(key);
    old.extend(rpv_core::md5::md5(&payload));
    old.extend(&payload);
    fs::write(cache.path(&key), &old).unwrap();
    assert!(cache.load(&key).is_none());
    // The scan measures again and rewrites it in the new format.
    let path = root.join("video");
    fs::write(&path, b"video").unwrap();
    let id = identity(&path).unwrap();
    fs::write(cache.path(&id), &old).unwrap();
    let job = Scan::spawn_with(path, root.clone(), |_, _| {
        Ok(Report {
            high_db: Some(-19.0),
            upscaled: true,
            ..Report::empty()
        })
    })
    .unwrap();
    let report = job
        .receive
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap();
    assert!(!report.cached && report.upscaled);
    assert_eq!(cache.load(&id).unwrap().1, Some(-19.0));
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn cache_publication_is_atomic_and_concurrent_writers_leave_no_temporary_files() {
    let root = folder();
    let cache = Arc::new(Cache::new(root.clone()));
    let key = [9; 16];
    cache
        .save(&key, &grain::empty(), None, Content::Unknown, &[0.0; 8])
        .unwrap();
    std::thread::scope(|scope| {
        for _ in 0..2 {
            let cache = cache.clone();
            scope.spawn(move || {
                for _ in 0..20 {
                    cache
                        .save(&key, &grain::empty(), None, Content::Unknown, &[0.0; 8])
                        .unwrap();
                }
            });
        }
        for _ in 0..100 {
            assert!(cache.load(&key).is_some());
        }
    });
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn worker_returns_immediately_and_drop_cancels_without_waiting_or_publishing() {
    let root = folder();
    let path = root.join("video");
    fs::write(&path, b"video").unwrap();
    let (started, ready) = mpsc::channel();
    let (done, finished) = mpsc::channel();
    let job = Scan::spawn_with(path, root.join("cache"), move |_, cancel| {
        #[cfg(target_os = "linux")]
        // SAFETY: inspect the current test worker, without changing scheduling.
        unsafe {
            assert_eq!(libc::getpriority(libc::PRIO_PROCESS, 0), 19);
            assert_eq!(libc::sched_getscheduler(0), libc::SCHED_IDLE);
        }
        started.send(()).unwrap();
        while !cancel.load(Ordering::Acquire) {
            std::thread::yield_now();
        }
        done.send(()).unwrap();
        Err("cancelled".into())
    })
    .unwrap();
    ready.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(job.poll().is_none());
    drop(job);
    finished.recv_timeout(Duration::from_secs(10)).unwrap();
    assert!(!root.join("cache").exists());
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn cached_worker_never_decodes_and_invalid_cache_is_remeasured() {
    let root = folder();
    let path = root.join("video");
    fs::write(&path, b"video").unwrap();
    let cache = root.join("cache");
    let key = identity(&path).unwrap();
    Cache::new(cache.clone())
        .save(&key, &grain::empty(), None, Content::Unknown, &[0.0; 8])
        .unwrap();
    let job = Scan::spawn_with(path.clone(), cache.clone(), |_, _| {
        panic!("cache hit decoded")
    })
    .unwrap();
    assert!(
        job.receive
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap()
            .cached
    );
    fs::write(Cache::new(cache.clone()).path(&key), b"corrupt").unwrap();
    let job = Scan::spawn_with(path, cache.clone(), |_, _| Ok(Report::empty())).unwrap();
    assert!(
        !job.receive
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .unwrap()
            .cached
    );
    assert!(Cache::new(cache).load(&key).is_some());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn native_scanner_uses_software_keyframes_and_honors_pre_cancel() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let path = root.join("test-data/matrix-h264-aac.mkv");
    let cancel = AtomicBool::new(true);
    assert!(scan(&path, &cancel).is_err());
    cancel.store(false, Ordering::Release);
    for relative in [
        "test-data/matrix-h264-aac.mkv",
        "test-data/hevc.mkv",
        "test-data/av1.mkv",
        "crates/rpv-vp9sw/tests/data/tiny.webm",
    ] {
        let report =
            scan(&root.join(relative), &cancel).unwrap_or_else(|e| panic!("{relative}: {e}"));
        assert!(!report.timestamps.is_empty(), "{relative}");
        assert!(report.timestamps.windows(2).all(|w| w[0] < w[1]));
        assert!(grain::decode(&grain::encode(&report.model)).is_some());
    }
}

#[test]
fn changed_source_is_not_published_and_failed_cache_writes_keep_the_model() {
    let root = folder();
    let path = root.join("video");
    fs::write(&path, b"video").unwrap();
    let cache = root.join("cache");
    let job = Scan::spawn_with(path.clone(), cache.clone(), |path, _| {
        fs::write(path, b"changed video").unwrap();
        Ok(Report::empty())
    })
    .unwrap();
    assert!(
        job.receive
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .is_err()
    );
    assert!(!cache.exists());
    fs::write(&cache, b"not a directory").unwrap();
    let job = Scan::spawn_with(path, cache, |_, _| Ok(Report::empty())).unwrap();
    assert!(
        job.receive
            .recv_timeout(Duration::from_secs(10))
            .unwrap()
            .is_ok()
    );
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn playback_polls_a_cached_model_with_an_injected_directory() {
    let root = folder();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/matrix-h264-aac.mkv");
    let cache = root.join("cache");
    Cache::new(cache.clone())
        .save(
            &identity(&path).unwrap(),
            &grain::empty(),
            None,
            Content::Unknown,
            &[0.0; 8],
        )
        .unwrap();
    let mut playback = crate::playback::Playback::open(&path).unwrap();
    playback.start_grain_scan(&path, cache);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(model) = playback.grain_model() {
            assert_eq!(model.num_y_points, 0);
            break;
        }
        assert!(Instant::now() < deadline, "cached result was not delivered");
        std::thread::yield_now();
    }
    drop(playback);
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn a_cached_mark_is_known_right_after_open_before_any_poll() {
    let root = folder();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/matrix-h264-aac.mkv");
    let cache = root.join("cache");
    Cache::new(cache.clone())
        .save(
            &identity(&path).unwrap(),
            &grain::empty(),
            Some(-20.1),
            Content::Unknown,
            &[0.0; 8],
        )
        .unwrap();
    let mut playback = crate::playback::Playback::open(&path).unwrap();
    assert!(!playback.upscaled_master());
    playback.start_grain_scan(&path, cache);
    // No poll, no waiting: the first picture already sees the mark and the model.
    assert!(playback.upscaled_master());
    assert!(playback.grain_model().is_some());
    drop(playback);
    // Uncached: nothing is known until the worker reports.
    let cache = root.join("empty-cache");
    let mut playback = crate::playback::Playback::open(&path).unwrap();
    playback.start_grain_scan(&path, cache);
    assert!(!playback.upscaled_master());
    drop(playback);
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn the_new_cache_uses_its_own_extension_and_leaves_old_files_alone() {
    let root = folder();
    let file = root.join("video");
    fs::write(&file, b"video").unwrap();
    let cache = Cache::new(root.join("cache"));
    let key = identity(&file).unwrap();
    assert_eq!(cache.path(&key).extension().unwrap(), "grain4");
    // Entries of the older builds under the same hash: never read, never overwritten.
    fs::create_dir_all(&cache.root).unwrap();
    let olds = ["grain", "grain2", "grain3"].map(|e| cache.path(&key).with_extension(e));
    for old in &olds {
        fs::write(old, b"older build").unwrap();
    }
    assert!(cache.load(&key).is_none() && cached(&file, root.join("cache")).is_none());
    cache
        .save(&key, &grain::empty(), None, Content::Unknown, &[0.0; 8])
        .unwrap();
    assert!(cache.load(&key).is_some());
    for old in &olds {
        assert_eq!(fs::read(old).unwrap(), b"older build");
    }
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn cache_round_trips_the_floor_and_refuses_a_truncated_or_flipped_entry() {
    let root = folder();
    let cache = Cache::new(root.clone());
    let key = [7; 16];
    let floor = [0.0, 0.5, 1.03125, 1.5, 2.0, 3.25, 7.96875, 20.0];
    cache
        .save(&key, &grain::empty(), None, Content::Anime, &floor)
        .unwrap();
    let (_, _, _, loaded) = cache.load(&key).unwrap();
    // Stored in 1/32 steps and clamped at 255/32.
    assert_eq!(
        loaded,
        [0.0, 0.5, 1.03125, 1.5, 2.0, 3.25, 7.96875, 255.0 / 32.0]
    );
    let good = fs::read(cache.path(&key)).unwrap();
    for len in 0..good.len() {
        fs::write(cache.path(&key), &good[..len]).unwrap();
        assert!(cache.load(&key).is_none(), "length {len}");
    }
    // Every bit of the floor bytes is covered by the checksum.
    for byte in 37 + 10..37 + 18 {
        let mut flipped = good.clone();
        flipped[byte] ^= 0x10;
        fs::write(cache.path(&key), &flipped).unwrap();
        assert!(cache.load(&key).is_none(), "byte {byte}");
    }
    // A file of the previous format (version 3, no floor bytes) sits under another name and is ignored.
    let old = cache.path(&key).with_extension("grain3");
    fs::write(&old, b"RPVC\x03older").unwrap();
    fs::write(cache.path(&key), &good).unwrap();
    assert!(cache.load(&key).is_some());
    assert_eq!(fs::read(&old).unwrap(), b"RPVC\x03older");
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn cache_round_trips_the_content_outcome_and_treats_a_bad_entry_as_a_miss() {
    let root = folder();
    let cache = Cache::new(root.clone());
    let key = [6; 16];
    for content in [Content::Unknown, Content::Anime, Content::Film] {
        cache
            .save(&key, &grain::empty(), Some(-12.0), content, &[0.0; 8])
            .unwrap();
        let (_, high_db, loaded, _) = cache.load(&key).unwrap();
        assert_eq!((high_db, loaded), (Some(-12.0), content));
    }
    cache
        .save(&key, &grain::empty(), None, Content::Anime, &[0.0; 8])
        .unwrap();
    let good = fs::read(cache.path(&key)).unwrap();
    // Truncated at every length: never a panic, never an outcome.
    for len in 0..good.len() {
        fs::write(cache.path(&key), &good[..len]).unwrap();
        assert!(cache.load(&key).is_none(), "length {len}");
    }
    // An outcome byte nobody wrote (with a valid checksum) is a miss too.
    let mut payload = good[37..].to_vec();
    payload[9] = 7;
    let mut bad = good[..21].to_vec();
    bad.extend(rpv_core::md5::md5(&payload));
    bad.extend(&payload);
    fs::write(cache.path(&key), &bad).unwrap();
    assert!(cache.load(&key).is_none());
    // An entry of the previous format (version 2, no outcome byte) is a miss, measured again.
    let mut old = good[..5].to_vec();
    old[4] = 2;
    let mut payload = good[37..46].to_vec();
    payload.extend(grain::encode(&grain::empty()));
    old.extend(key);
    old.extend(rpv_core::md5::md5(&payload));
    old.extend(&payload);
    fs::write(cache.path(&key), &old).unwrap();
    assert!(cache.load(&key).is_none());
    fs::remove_dir_all(root).unwrap();
}
#[test]
fn a_cached_outcome_is_known_right_after_open_and_a_fresh_scan_delivers_it() {
    let root = folder();
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test-data/matrix-h264-aac.mkv");
    let cache = root.join("cache");
    Cache::new(cache.clone())
        .save(
            &identity(&path).unwrap(),
            &grain::empty(),
            None,
            Content::Anime,
            &[0.0; 8],
        )
        .unwrap();
    let mut playback = crate::playback::Playback::open(&path).unwrap();
    assert_eq!(playback.content(), Content::Unknown);
    playback.start_grain_scan(&path, cache);
    // No poll, no waiting: the first picture already sees the outcome.
    assert_eq!(playback.content(), Content::Anime);
    drop(playback);
    // Uncached: unknown until the worker reports, then the worker's outcome.
    let cache = root.join("empty-cache");
    let mut playback = crate::playback::Playback::open(&path).unwrap();
    playback.start_grain_scan(&path, cache);
    assert_eq!(playback.content(), Content::Unknown);
    drop(playback);
    // The worker's outcome is stored and read back.
    let file = root.join("video");
    fs::write(&file, b"video").unwrap();
    let job = Scan::spawn_with(file.clone(), root.join("c2"), |_, _| {
        Ok(Report {
            content: Content::Film,
            ..Report::empty()
        })
    })
    .unwrap();
    let report = job
        .receive
        .recv_timeout(Duration::from_secs(10))
        .unwrap()
        .unwrap();
    assert_eq!(report.content, Content::Film);
    assert_eq!(
        cached(&file, root.join("c2")).unwrap().content,
        Content::Film
    );
    fs::remove_dir_all(root).unwrap();
}
