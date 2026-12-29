mod support;

use std::time::Duration;

use video_fetch_lib::testing::JobStatus;

/// Value: protects=the keyframe fix (-g) and the fixture's segmentability;
/// fails_when=-g/-keyint_min/-sc_threshold removed (video collapses to one
/// segment) or the master manifest stops mapping to numeric-format variants;
/// why_new=the probe proved the default keyframe interval produced a single
/// 6s video segment; seam=none
#[tokio::test]
async fn fixture_synthesizes_a_multi_segment_hls_set() {
    let ffmpeg = support::harness::find_sidecar("ffmpeg");
    let fx = support::fixture::ensure(&ffmpeg);
    assert!(
        fx.video_segments >= 6,
        "video segments: {}",
        fx.video_segments
    );
    assert!(
        fx.audio_segments >= 6,
        "audio segments: {}",
        fx.audio_segments
    );
    for name in ["master.m3u8", "v.m3u8", "a.m3u8", "v0.ts", "a0.ts"] {
        assert!(fx.dir.join(name).is_file(), "missing fixture file {name}");
    }
    // Naming shape: numeric format ids, same as production (see the spec).
    let master = std::fs::read_to_string(fx.dir.join("master.m3u8")).unwrap();
    assert!(master.contains("BANDWIDTH="));
    assert!(
        !master.contains("EXT-X-MEDIA"),
        "fixture must map to numeric format ids"
    );
}

/// Value: protects=server request classification and the gate; fails_when=
/// fragments counted as playlists (zero-redownload asserts break) or the gate
/// releases early; why_new=no local server exists yet; seam=none
#[tokio::test]
async fn server_classifies_requests_and_holds_the_gate() {
    let ffmpeg = support::harness::find_sidecar("ffmpeg");
    let fx = support::fixture::ensure(&ffmpeg);
    let srv = support::server::TestServer::start(&fx.dir);

    // Plain GET: playlists and fragments land in their own buckets
    let body = support::server::get_text(&srv.url(1, "master.m3u8"));
    assert!(body.contains("#EXTM3U"));
    let _ = support::server::get_text(&srv.url(1, "v0.ts"));
    let _ = support::server::get_text(&srv.url(1, "a0.ts"));
    let c = srv.counts(1);
    assert_eq!(
        (c.playlists, c.video_fragments, c.audio_fragments),
        (1, 1, 1)
    );

    // Gate: the next fragment request is held until explicitly released
    srv.arm_gate_on_next_fragment(1);
    let url = srv.url(1, "v1.ts");
    let fetch = tokio::task::spawn_blocking(move || support::server::get_text(&url));
    assert!(srv.wait_gate_engaged(Duration::from_secs(10)).await);
    assert!(!fetch.is_finished(), "gated request must still be pending");
    srv.release_gate();
    let _ = fetch.await.unwrap();
    assert_eq!(srv.counts(1).video_fragments, 2);

    // Ordinal gate: video 2's first fragment passes, the second is held
    srv.arm_gate_on_nth_fragment(2, 2);
    let _ = support::server::get_text(&srv.url(2, "v0.ts"));
    let url = srv.url(2, "v1.ts");
    let fetch = tokio::task::spawn_blocking(move || support::server::get_text(&url));
    assert!(srv.wait_gate_engaged(Duration::from_secs(10)).await);
    assert!(!fetch.is_finished(), "gated request must still be pending");
    srv.release_gate();
    let _ = fetch.await.unwrap();
    assert_eq!(srv.counts(2).video_fragments, 2);
}

/// Value: protects=HEAD/Range tolerance (yt-dlp's resume probing may send
/// either); fails_when=HEAD answered with a body or Range requests answered 404;
/// why_new=unverified assumption from the reviews; seam=none
#[tokio::test]
async fn server_tolerates_head_and_range() {
    let ffmpeg = support::harness::find_sidecar("ffmpeg");
    let fx = support::fixture::ensure(&ffmpeg);
    let srv = support::server::TestServer::start(&fx.dir);
    let head = support::server::request(&srv.url(1, "a0.ts"), "HEAD", &[]);
    assert!(head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200"));
    let ranged = support::server::request(&srv.url(1, "a0.ts"), "GET", &[("Range", "bytes=0-9")]);
    assert!(ranged.contains(" 200 ") || ranged.contains(" 206 "));
}

/// Value: protects=the whole download→merge→deliver pipeline over the real
/// sidecars plus the production fragment naming shape (.f<digits>.<ext>,
/// has_fragment_infix); fails_when=the pinned pair stops merging, the
/// delivered file loses a stream, or the engine starts naming fragments in a
/// shape the unmerged-stream guard cannot match; why_new=no test drives a real
/// yt-dlp/ffmpeg pair; seam=none. Measured (aarch64-apple-darwin, pinned pair):
/// the merge lands as `clip-1.mp4`; the harness globs `clip-1.*` instead of
/// hardcoding the container.
#[tokio::test]
async fn download_completes_and_delivers_a_merged_file() {
    let h = support::harness::Harness::new(1);
    let job = h.enqueue(1);

    // Hold the first fragment so the work dir exists mid-flight: this is the
    // only moment fragments are observable before delivery.
    h.server.arm_gate_on_next_fragment(1);
    assert!(h.server.wait_gate_engaged(Duration::from_secs(60)).await);
    support::oracles::assert_fragment_naming(&h.work_dir_of(&job.id));
    h.server.release_gate();

    h.wait_status(&job.id, JobStatus::Done, Duration::from_secs(120))
        .await;

    let c = h.server.counts(1);
    let fx = support::fixture::ensure(&h.ffmpeg);
    assert_eq!(c.video_fragments, fx.video_segments);
    assert_eq!(c.audio_fragments, fx.audio_segments);

    let delivered = h.delivered_path(1);
    support::oracles::assert_delivered_merged(&h.ffmpeg, &delivered);

    // The work dir is cleaned on completion (gone or empty)
    support::oracles::assert_no_stray_media_files(&h.work_dir_of(&job.id));
}

/// Value: protects=pause keeps fragments and resume continues from the
/// breakpoint (per-stream request accounting, playlists excluded, tolerance
/// +2 for the interrupted fragment's fail+retry); fails_when=the resume
/// delivers nothing merged, the pause drops the work dir, the delivered
/// job's work dir keeps stray media afterwards, or per-stream requests
/// exceed segments+2; why_new=the spike verified this only by hand;
/// seam=none
#[tokio::test]
async fn pause_resume_finishes_without_redownloading() {
    let h = support::harness::Harness::new(1);
    let job = h.enqueue(1);
    h.server.arm_gate_on_next_fragment(1);
    assert!(h.server.wait_gate_engaged(Duration::from_secs(60)).await);

    h.manager.pause(&job.id).await.unwrap();
    h.wait_status(&job.id, JobStatus::Paused, Duration::from_secs(60))
        .await;
    h.server.release_gate();

    // Pause keeps the work dir (fragments / `.part`)
    let wd = h.work_dir_of(&job.id);
    assert!(wd.is_dir(), "pause must keep the work dir");

    h.manager.resume(&job.id).await.unwrap();
    h.wait_status(&job.id, JobStatus::Done, Duration::from_secs(120))
        .await;

    let c = h.server.counts(1);
    let fx = support::fixture::ensure(&h.ffmpeg);
    assert!(
        c.video_fragments <= fx.video_segments + 2,
        "video re-downloaded: {c:?}"
    );
    assert!(
        c.audio_fragments <= fx.audio_segments + 2,
        "audio re-downloaded: {c:?}"
    );
    support::oracles::assert_delivered_merged(&h.ffmpeg, &h.delivered_path(1));
    support::oracles::assert_no_stray_media_files(&h.work_dir_of(&job.id));
}

/// Value: protects=resume continuing from the breakpoint — the three fragments
/// completed before the pause are not re-fetched (a full restart would push
/// video requests past segments+2); fails_when=resume restarts the transfer
/// from zero, the pause drops the work dir, or delivery breaks; why_new=the
/// first-fragment pause cannot distinguish resume from restart under the
/// tolerance (observed when Task 5's mutation failed to go red); seam=none
#[tokio::test]
async fn resume_does_not_refetch_completed_fragments() {
    let h = support::harness::Harness::new(1);
    let job = h.enqueue(1);
    h.server.arm_gate_on_nth_fragment(1, 4); // hold the fourth fragment request
    assert!(h.server.wait_gate_engaged(Duration::from_secs(60)).await);
    let paused_at = h.server.counts(1);
    assert!(
        paused_at.video_fragments >= 4,
        "expected three completed fragments plus one held: {paused_at:?}"
    );

    h.manager.pause(&job.id).await.unwrap();
    h.wait_status(&job.id, JobStatus::Paused, Duration::from_secs(60))
        .await;
    h.server.release_gate();

    h.manager.resume(&job.id).await.unwrap();
    h.wait_status(&job.id, JobStatus::Done, Duration::from_secs(120))
        .await;

    let c = h.server.counts(1);
    let fx = support::fixture::ensure(&h.ffmpeg);
    assert!(
        c.video_fragments <= fx.video_segments + 2,
        "video re-downloaded: {c:?}"
    );
    assert!(
        c.audio_fragments <= fx.audio_segments + 2,
        "audio re-downloaded: {c:?}"
    );
    support::oracles::assert_delivered_merged(&h.ffmpeg, &h.delivered_path(1));
    support::oracles::assert_no_stray_media_files(&h.work_dir_of(&job.id));
}

/// Value: protects=the production restart sequence (shutdown_for_exit →
/// manager lands → orphan cleanup with keep-list → reconcile) and
/// the paused job's work dir surviving cleanup_orphan_work_dirs;
/// fails_when=the restart sequence drops the paused row, orphan cleanup
/// deletes the paused job's work dir, or the resumed download delivers no
/// merged file; why_new=0.4.1's known-risk area, hand-verified only;
/// seam=none
#[tokio::test]
async fn paused_job_survives_a_relaunch_and_resumes() {
    let mut h = support::harness::Harness::new(1);
    let job = h.enqueue(1);
    h.server.arm_gate_on_next_fragment(1);
    assert!(h.server.wait_gate_engaged(Duration::from_secs(60)).await);
    h.manager.pause(&job.id).await.unwrap();
    h.wait_status(&job.id, JobStatus::Paused, Duration::from_secs(60))
        .await;
    h.server.release_gate();

    let wd = h.work_dir_of(&job.id);
    assert!(wd.is_dir());

    h.clean_restart();

    assert_eq!(
        h.job(&job.id).status,
        JobStatus::Paused,
        "relaunch must keep the paused row"
    );
    assert!(
        wd.is_dir(),
        "orphan cleanup must keep a paused job's work dir"
    );

    h.manager.resume(&job.id).await.unwrap();
    h.wait_status(&job.id, JobStatus::Done, Duration::from_secs(120))
        .await;
    support::oracles::assert_delivered_merged(&h.ffmpeg, &h.delivered_path(1));
}

/// Value: protects=the quit half of a relaunch — a runner parked on the
/// semaphore is abandoned by the quit instead of being left to wake on the
/// permit the kill frees; fails_when=quit_clean stops abandoning runner tasks,
/// so the queued job starts downloading before the relaunch and the runner the
/// relaunch spawns then races it over one work dir; why_new=a quit that only
/// killed children left queued runners parked and alive, which flaked the
/// queued-restart test on ubuntu-22.04/arm and windows-latest; seam=none
#[tokio::test]
async fn a_clean_quit_leaves_no_runner_to_start_a_queued_job() {
    let mut h = support::harness::Harness::new(1);
    // One job parks mid-download holding the only permit; the next queues
    // behind it with a runner of its own, parked on the semaphore.
    let _running = h.enqueue(1);
    h.server.arm_gate_on_next_fragment(1);
    assert!(h.server.wait_gate_engaged(Duration::from_secs(60)).await);
    let queued = h.enqueue(2);
    assert_eq!(h.job(&queued.id).status, JobStatus::Pending);

    h.server.release_gate();
    h.quit_clean();
    // The kill frees the only permit, so a runner the quit failed to abandon
    // starts downloading right here: the row flips to Running and fragments
    // land in the work dir. Nothing else can move this row while the window is
    // open, which is what makes the asserts below deterministic.
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        h.job(&queued.id).status,
        JobStatus::Pending,
        "a runner the quit should have abandoned started the queued job"
    );
    let leftovers: Vec<String> = std::fs::read_dir(h.work_dir_of(&queued.id))
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        leftovers.is_empty(),
        "the queued job's work dir must stay empty across the quit: {leftovers:?}"
    );

    // Only the relaunch may put a runner on this row.
    h.relaunch();
    assert_eq!(h.job(&queued.id).status, JobStatus::Paused);
}

/// Value: protects=queued rows landing in a resumable state across a
/// relaunch (a queued runner dies with the process and nothing restarts it);
/// fails_when=startup recovery leaves pending rows pending — they wait
/// forever and the per-row resume rejects them; why_new=the restart tests
/// covered only the paused/running shapes, and a pending row after restart
/// was the queue deadlock; seam=none
#[tokio::test]
async fn queued_jobs_survive_a_relaunch_as_paused_and_resume_all() {
    let mut h = support::harness::Harness::new(1);
    // One job parks mid-download holding the only permit; the next two queue
    // behind it as pending — exactly what a big enqueue leaves behind.
    let _running = h.enqueue(1);
    h.server.arm_gate_on_next_fragment(1);
    assert!(h.server.wait_gate_engaged(Duration::from_secs(60)).await);
    let q2 = h.enqueue(2);
    let q3 = h.enqueue(3);
    assert_eq!(h.job(&q2.id).status, JobStatus::Pending);
    assert_eq!(h.job(&q3.id).status, JobStatus::Pending);

    h.server.release_gate();
    h.clean_restart();

    // The queued rows lost their runner to the restart; recovery must land
    // them in the resumable state, not leave them waiting forever.
    for id in [&q2.id, &q3.id] {
        assert_eq!(
            h.job(id).status,
            JobStatus::Paused,
            "queued row {id} must be paused after the restart"
        );
    }

    h.manager.resume_all().await.unwrap();
    for id in [&q2.id, &q3.id] {
        h.wait_status(id, JobStatus::Done, Duration::from_secs(180))
            .await;
    }
    support::oracles::assert_delivered_merged(&h.ffmpeg, &h.delivered_path(2));
    support::oracles::assert_delivered_merged(&h.ffmpeg, &h.delivered_path(3));
}

/// Value: protects=cancel kills the whole tree (no orphans still writing),
/// drops the work dir, and stops all further traffic; fails_when=the group
/// kill regresses (orphan survives — the 0.4.0 macOS bug class) or cancel
/// leaves the work dir; why_new=the tree-kill had only a fake-script test;
/// seam=none
#[tokio::test]
async fn cancel_stops_everything_and_drops_the_workdir() {
    let h = support::harness::Harness::new(1);
    let job = h.enqueue(1);
    h.server.arm_gate_on_next_fragment(1);
    assert!(h.server.wait_gate_engaged(Duration::from_secs(60)).await);

    // Sanity: the scanner must observe a marker-bearing process while the
    // downloader is parked. The sleeper proves the scan path itself; the
    // real-downloader check then only depends on yt-dlp's argv shape.
    let mut sleeper = support::oracles::spawn_marker_sleeper(&h.marker());
    assert!(
        support::oracles::wait_for_live_processes(&h.marker(), Duration::from_secs(60)).await,
        "scanner must see the marker sleeper; evidence: {}",
        support::oracles::debug_process_snapshot(&h.marker())
    );
    let _ = sleeper.kill();
    let _ = sleeper.wait();

    assert!(
        support::oracles::wait_for_live_processes(&h.marker(), Duration::from_secs(60)).await,
        "scanner must see the running downloader; evidence: {}",
        support::oracles::debug_process_snapshot(&h.marker())
    );

    h.manager.cancel(&job.id).await.unwrap();
    h.wait_status(&job.id, JobStatus::Failed, Duration::from_secs(60))
        .await;
    assert!(
        h.job(&job.id).error.unwrap_or_default().contains("取消"),
        "cancel must mark the job with the cancel message"
    );
    h.server.release_gate();

    assert!(
        !h.work_dir_of(&job.id).exists(),
        "cancel must drop the work dir"
    );

    // Stray processes: anything still carrying this harness's work root in argv must be gone
    support::oracles::wait_no_stray_processes(&h.marker(), Duration::from_secs(60)).await;

    // Silence: no further requests (auxiliary oracle)
    let before = h.server.counts(1);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(
        before,
        h.server.counts(1),
        "requests continued after cancel"
    );
}

/// Value: protects=the paused job keeping the active-queue slot
/// (has_active_job includes Paused) and releasing it on cancel;
/// fails_when=enqueue accepts a duplicate while one is paused; why_new=the
/// design doc flagged find_job_conflict/has_active_job as easy to miss;
/// seam=none
#[tokio::test]
async fn a_paused_job_keeps_its_active_slot() {
    let h = support::harness::Harness::new(1);
    let job = h.enqueue(1);
    h.server.arm_gate_on_next_fragment(1);
    assert!(h.server.wait_gate_engaged(Duration::from_secs(60)).await);
    h.manager.pause(&job.id).await.unwrap();
    h.wait_status(&job.id, JobStatus::Paused, Duration::from_secs(60))
        .await;
    h.server.release_gate();

    // A second attempt with the same video id must be rejected — and each
    // attempt needs a fresh job: enqueue takes it by value.
    let err = h.manager.enqueue(h.job_for(1), false).unwrap_err();
    assert!(err.to_string().contains("已在下载队列中"), "got: {err}");

    h.manager.cancel(&job.id).await.unwrap();
    h.wait_status(&job.id, JobStatus::Failed, Duration::from_secs(60))
        .await;
    h.manager
        .enqueue(h.job_for(1), false)
        .expect("slot released after cancel");
}

/// Value: protects=pause releasing the semaphore so the next queued job
/// starts, plus pause_all/resume_all round-tripping the queue; fails_when=
/// the permit stays held by a paused job or the all-ops miss a state;
/// why_new=queue-level ops lack real-binary coverage; seam=none
#[tokio::test]
async fn pause_all_resume_all_round_trips_the_queue() {
    let h = support::harness::Harness::new(1); // concurrency 1
    let a = h.enqueue(1);
    let b = h.enqueue(2);
    h.server.arm_gate_on_next_fragment(1);
    assert!(h.server.wait_gate_engaged(Duration::from_secs(60)).await);

    h.manager.pause(&a.id).await.unwrap();
    h.wait_status(&a.id, JobStatus::Paused, Duration::from_secs(60))
        .await;
    h.server.release_gate();
    // The permit must be released so b takes over
    h.wait_status(&b.id, JobStatus::Running, Duration::from_secs(60))
        .await;

    let paused = h.manager.pause_all().await.unwrap();
    assert_eq!(paused.paused, 1, "only b was still active");
    h.wait_status(&b.id, JobStatus::Paused, Duration::from_secs(60))
        .await;

    let resumed = h.manager.resume_all().await.unwrap();
    assert_eq!(resumed.resumed, 2);
    h.wait_status(&a.id, JobStatus::Done, Duration::from_secs(120))
        .await;
    h.wait_status(&b.id, JobStatus::Done, Duration::from_secs(120))
        .await;
}

fn files_with_prefix(dir: &std::path::Path, prefix: &str) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .expect("read save dir")
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().starts_with(prefix))
                .unwrap_or(false)
        })
        .collect()
}

fn assert_no_staging(dir: &std::path::Path) {
    let staging = files_with_prefix(dir, ".videofetch-");
    assert!(staging.is_empty(), "staging files left behind: {staging:?}");
}

/// Value: protects=the full delivery path through the cross-volume copy
/// fallback (work dir → save dir); fails_when=the fallback loses or truncates
/// the product, or leaves a staging file; why_new=the fallback had no
/// manager-level coverage; seam=force_copy_delivery (test-utils): the flag
/// forces the fallback a test cannot reach otherwise (`rename` succeeds
/// within one volume).
#[tokio::test]
async fn cross_volume_delivery_through_the_manager_delivers_the_product() {
    let _force = video_fetch_lib::testing::force_copy_delivery();
    let h = support::harness::Harness::new(1);
    let job = h.enqueue(1);
    h.wait_status(&job.id, JobStatus::Done, Duration::from_secs(120))
        .await;
    let delivered = h.delivered_path(1);
    support::oracles::assert_delivered_merged(&h.ffmpeg, &delivered);
    assert_no_staging(&h.save_dir);
}

/// Value: protects=two jobs delivering to one destination through the copy
/// fallback; fails_when=an attempt shares another's staging file (publishing
/// a truncated product as Done, or failing with anything but the known
/// destination-exists rule), or staging files survive; why_new=the post-0.4.2
/// review found the shared staging name; seam=force_copy_delivery.
///
/// The interleaving is timing-dependent; the deterministic pins for the
/// staging collision are the fsutil unit tests. This test exercises the real
/// manager path and rejects every failure mode the collision can produce.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_same_destination_jobs_never_share_staging() {
    let _force = video_fetch_lib::testing::force_copy_delivery();
    let h = support::harness::Harness::new(2);

    let mut a = h.job_for(1);
    a.output_template = "same.%(ext)s".into();
    let mut b = h.job_for(2);
    b.output_template = "same.%(ext)s".into();
    let a = h.manager.enqueue(a, false).expect("enqueue a");
    let b = h.manager.enqueue(b, false).expect("enqueue b");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        let ja = h.job(&a.id);
        let jb = h.job(&b.id);
        let terminal = |s: &JobStatus| matches!(s, JobStatus::Done | JobStatus::Failed);
        if terminal(&ja.status) && terminal(&jb.status) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "jobs did not settle: a={:?} b={:?}",
            ja.status,
            jb.status
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let ja = h.job(&a.id);
    let jb = h.job(&b.id);
    for job in [&ja, &jb] {
        if job.status == JobStatus::Failed {
            let err = job.error.clone().unwrap_or_default();
            assert!(
                err.contains("destination exists"),
                "unexpected delivery failure: {err}"
            );
        }
    }
    assert!(
        ja.status == JobStatus::Done || jb.status == JobStatus::Done,
        "at least one delivery must land: a={:?} b={:?}",
        ja.status,
        jb.status
    );

    let delivered = files_with_prefix(&h.save_dir, "same.");
    assert_eq!(delivered.len(), 1, "one destination file: {delivered:?}");
    support::oracles::assert_delivered_merged(&h.ffmpeg, &delivered[0]);
    assert_no_staging(&h.save_dir);
}

/// End-to-end YouTube job through the real manager + real yt-dlp/ffmpeg pair.
/// A wrapper records the exact argv and rewrites only the YouTube URL to the
/// local HLS fixture so the test stays offline and deterministic. It pins the
/// platform-scoped plumbing: the job reaches Done with a merged file, yt-dlp
/// receives `--js-runtimes deno:<path>` and `--no-playlist`, and the manager's
/// Bilibili cookie jar is never passed for a youtube job.
///
/// Value: protects=YouTube job download path, explicit Deno runtime wiring,
/// and cookie isolation; fails_when=platform config drops --js-runtimes, the
/// youtube job leaks --cookies, or the merge pipeline regresses for youtube.
#[cfg(unix)]
#[tokio::test]
async fn youtube_job_downloads_with_deno_and_without_bilibili_cookies() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;
    use video_fetch_lib::testing::{AppSettings, Db, DownloadJob, DownloadManager, YtDlpConfig};

    let ffmpeg = support::harness::find_sidecar("ffmpeg");
    let real_ytdlp = support::harness::find_sidecar("yt-dlp");
    let fx = support::fixture::ensure(&ffmpeg);
    let server = support::server::TestServer::start(&fx.dir);
    let local_url = server.url(1, "master.m3u8");

    let tmp = tempfile::tempdir().expect("tempdir");

    struct ProcessGuard {
        marker: String,
    }
    impl Drop for ProcessGuard {
        fn drop(&mut self) {
            support::oracles::kill_processes_containing(&self.marker);
        }
    }
    let _process_guard = ProcessGuard {
        marker: tmp.path().to_string_lossy().into_owned(),
    };

    let args_file = tmp.path().join("yt-args.txt");
    let deno = tmp.path().join("deno");
    let cookies = tmp.path().join("cookies.txt");
    std::fs::write(&deno, b"dummy-deno").unwrap();
    std::fs::write(&cookies, b"# Netscape HTTP Cookie File\n").unwrap();

    let wrapper = tmp.path().join("yt-dlp-wrapper");
    // Use bash arrays for a clean URL substitution while recording argv.
    let wrapper_src = format!(
        "#!/bin/bash\n\
         args=()\n\
         replaced=0\n\
         for a in \"$@\"; do\n\
           printf '%s\\n' \"$a\" >> \"{args_file}\"\n\
           case \"$a\" in\n\
             https://www.youtube.com/watch?v=*|https://youtu.be/*|https://m.youtube.com/watch?v=*)\n\
               printf 'REPLACED=%s\\n' \"$a\" >> \"{args_file}\"\n\
               args+=(\"{local}\")\n\
               replaced=1\n\
               ;;\n\
             *)\n\
               args+=(\"$a\")\n\
               ;;\n\
           esac\n\
         done\n\
         if [ \"$replaced\" != 1 ]; then\n\
           printf 'NO_REPLACEMENT\\n' >> \"{args_file}\"\n\
           exit 99\n\
         fi\n\
         exec \"{real}\" \"${{args[@]}}\"\n",
        args_file = args_file.display(),
        local = local_url,
        real = real_ytdlp.display(),
    );
    std::fs::write(&wrapper, wrapper_src).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();

    let work_root = tmp.path().join("work");
    let save_dir = tmp.path().join("downloads");
    std::fs::create_dir_all(&work_root).unwrap();
    std::fs::create_dir_all(&save_dir).unwrap();
    let db_path = tmp.path().join("jobs.db");
    let settings = AppSettings {
        save_dir: save_dir.to_string_lossy().into_owned(),
        concurrency: 1,
        filename_template: "yt_clip.%(ext)s".into(),
        skip_existing: false,
        ..AppSettings::default()
    };
    let cfg = YtDlpConfig {
        yt_dlp_path: wrapper,
        ffmpeg_path: Some(ffmpeg.clone()),
        deno_path: Some(deno.clone()),
    };
    let manager = DownloadManager::with_ytdlp(
        Db::open(&db_path).expect("open test db"),
        settings,
        cfg,
        Some(cookies.clone()),
        Arc::new(support::harness::CountingEmitter::default()),
        work_root,
    )
    .expect("build manager");

    let job = manager
        .enqueue(
            DownloadJob {
                id: String::new(),
                url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".into(),
                video_id: "dQw4w9WgXcQ".into(),
                page_index: 1,
                format_id: "bestvideo+bestaudio".into(),
                audio_format: None,
                title: "yt clip".into(),
                uploader: String::new(),
                output_template: "yt_clip.%(ext)s".into(),
                status: JobStatus::Pending,
                progress: 0.0,
                error: None,
                output_path: None,
                thumbnail_url: None,
                duration_secs: None,
                file_size: None,
                created_at: None,
                batch_id: None,
                platform: "youtube".into(),
                updated_at: None,
                package: None,
            },
            false,
        )
        .expect("enqueue youtube job");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    loop {
        let current = manager
            .list()
            .unwrap()
            .into_iter()
            .find(|j| j.id == job.id)
            .expect("job row");
        if current.status == JobStatus::Done {
            break;
        }
        assert!(
            current.status != JobStatus::Failed,
            "youtube job failed: {:?}",
            current.error
        );
        assert!(
            tokio::time::Instant::now() < deadline,
            "youtube job did not finish; status={:?}",
            current.status
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let delivered = files_with_prefix(&save_dir, "yt_clip.");
    assert_eq!(delivered.len(), 1, "one youtube deliverable: {delivered:?}");
    support::oracles::assert_delivered_merged(&ffmpeg, &delivered[0]);

    let recorded = std::fs::read_to_string(&args_file).unwrap();
    let args: Vec<&str> = recorded.lines().collect();
    assert!(args.contains(&"--no-playlist"));
    let js_pos = args
        .iter()
        .position(|a| *a == "--js-runtimes")
        .expect("youtube job must pass --js-runtimes");
    assert_eq!(args[js_pos + 1], format!("deno:{}", deno.display()));
    assert!(
        !args.contains(&"--cookies"),
        "youtube jobs must not receive the Bilibili cookie jar: {args:?}"
    );
    assert!(
        args.contains(&"https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
        "expected the canonical youtube URL in args: {args:?}"
    );
    assert!(
        recorded.contains("REPLACED="),
        "wrapper must record a matched replacement: {recorded}"
    );
    assert!(
        server.counts(1).playlists >= 1,
        "the wrapper must have routed the youtube URL to the local HLS fixture"
    );

    manager.shutdown_for_exit();
}
