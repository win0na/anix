    use std::env;

    use super::*;
    use rex_block::Plugin;
    use rex_block::testing::{Pane, Rex};

    // The testing harness gives every Rex instance the same block ids; the
    // plugin worker registries are process-global, so image tests serialize.
    static IMAGE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn write_png(
        path: &std::path::Path,
        width: u32,
        height: u32,
        color: impl Fn(u32, u32) -> [u8; 3],
    ) {
        use image::ImageEncoder as _;
        let mut image = image::RgbImage::new(width, height);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            *pixel = image::Rgb(color(x, y));
        }
        let file = File::create(path).unwrap();
        image::codecs::png::PngEncoder::new(file)
            .write_image(
                image.as_raw(),
                width,
                height,
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
    }

    fn write_rgba_png(
        path: &std::path::Path,
        width: u32,
        height: u32,
        color: impl Fn(u32, u32) -> [u8; 4],
    ) {
        use image::ImageEncoder as _;
        let mut image = image::RgbaImage::new(width, height);
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            *pixel = image::Rgba(color(x, y));
        }
        let file = File::create(path).unwrap();
        image::codecs::png::PngEncoder::new(file)
            .write_image(
                image.as_raw(),
                width,
                height,
                image::ExtendedColorType::Rgba8,
            )
            .unwrap();
    }

    struct EnvGuard {
        name: &'static str,
        original: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(name: &'static str, value: &str) -> Self {
            let original = std::env::var_os(name);
            // SAFETY: image tests serialize on the shared worker guard, and
            // only Viewer::new reads this variable.
            unsafe { std::env::set_var(name, value) };
            Self { name, original }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            // SAFETY: restored while the shared worker guard is still held.
            match &self.original {
                Some(value) => unsafe { std::env::set_var(self.name, value) },
                None => unsafe { std::env::remove_var(self.name) },
            }
        }
    }

    struct LoopbackPngServer {
        url: String,
        hits: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl LoopbackPngServer {
        fn start(body: Vec<u8>) -> Self {
            use std::io::{Read, Write};
            use std::net::TcpListener;
            use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let body = std::sync::Arc::new(body);
            let hits = std::sync::Arc::new(AtomicUsize::new(0));
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let thread_hits = hits.clone();
            let thread_stop = stop.clone();
            let thread = std::thread::spawn(move || {
                while !thread_stop.load(Ordering::SeqCst) {
                    let mut stream = match listener.accept() {
                        Ok((stream, _)) => stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(1));
                            continue;
                        }
                        Err(_) => break,
                    };
                    // The listener is nonblocking; accept can inherit that on
                    // macOS, so reading would race the client's request and
                    // close the socket before it arrives.
                    stream.set_nonblocking(false).unwrap();
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                    let mut request = Vec::new();
                    let mut buf = [0u8; 512];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        match stream.read(&mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => request.extend_from_slice(&buf[..n]),
                        }
                    }
                    if request.is_empty() {
                        continue;
                    }
                    thread_hits.fetch_add(1, Ordering::SeqCst);
                    let mut response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    )
                    .into_bytes();
                    response.extend_from_slice(&body);
                    let _ = stream.write_all(&response);
                    let _ = stream.flush();
                }
            });
            Self {
                url: format!("http://127.0.0.1:{port}/pic.png"),
                hits,
                stop,
                thread: Some(thread),
            }
        }

        fn hits(&self) -> usize {
            self.hits
                .load(std::sync::atomic::Ordering::SeqCst)
        }

        fn stop_and_join(&mut self) -> usize {
            self.stop
                .store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            self.hits()
        }

        fn finish(mut self) -> usize {
            self.stop_and_join()
        }
    }

    impl Drop for LoopbackPngServer {
        fn drop(&mut self) {
            let _ = self.stop_and_join();
        }
    }

    fn open_markdown_pane(
        rex: &Rex,
        dir: &std::path::Path,
        markdown: &std::path::Path,
    ) -> Pane {
        rex.open(
            CREATOR,
            json!({
                "root": dir.to_str().unwrap(),
                "path": markdown.to_str().unwrap(),
            }),
        )
    }

    fn upload_count(pane: &Pane) -> usize {
        pane.graphics_commands()
            .into_iter()
            .filter(|command| command.keys.contains("a=t"))
            .count()
    }

    fn placement_count(pane: &Pane) -> usize {
        pane.graphics().map_or(0, |graphics| graphics.placements.len())
    }

    fn first_graphics_pixel(pane: &Pane) -> Option<[u8; 4]> {
        let graphics = pane.graphics()?;
        let image = graphics.images.first()?;
        let bytes = image.rgba.get(0..4)?;
        Some([bytes[0], bytes[1], bytes[2], bytes[3]])
    }

    fn wait_auto_hidden(pane: &Pane, hidden: bool) {
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let current = pane.call("current_file", json!({})).unwrap();
            if current["auto_hidden"] == hidden {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "auto_hidden never became {hidden}: {current}"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    fn screen_lines(pane: &Pane) -> Vec<String> {
        let screen = pane
            .call("screen", json!({"columns": 80, "rows": 24}))
            .unwrap();
        serde_json::from_value(screen["lines"].clone()).unwrap()
    }

    fn write_gif_sized(
        path: &std::path::Path,
        width: u32,
        height: u32,
        frames: &[([u8; 3], u32)],
    ) {
        let file = File::create(path).unwrap();
        let mut encoder = image::codecs::gif::GifEncoder::new(file);
        encoder.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
        for (rgb, delay_ms) in frames {
            let image = image::RgbaImage::from_pixel(
                width,
                height,
                image::Rgba([rgb[0], rgb[1], rgb[2], 255]),
            );
            let frame = image::Frame::from_parts(
                image,
                0,
                0,
                image::Delay::from_numer_denom_ms(*delay_ms, 1),
            );
            encoder.encode_frame(frame).unwrap();
        }
    }

    fn write_gif(path: &std::path::Path, frames: &[([u8; 3], u32)]) {
        write_gif_sized(path, 4, 4, frames);
    }

    fn start_viewer() -> Rex {
        Rex::start(Plugin::new().block::<Viewer>())
    }

    fn open_image_pane(rex: &Rex, path: &std::path::Path) -> Pane {
        rex.open(CREATOR, json!({"path": path.to_str().unwrap()}))
    }

    fn picture_pixel(picture: &Picture, x: u32, y: u32) -> [u8; 3] {
        let index = (y as usize * picture.width as usize + x as usize) * 3;
        [
            picture.rgb[index],
            picture.rgb[index + 1],
            picture.rgb[index + 2],
        ]
    }

    fn center_pixel(picture: &Picture) -> [u8; 3] {
        picture_pixel(picture, picture.width / 2, picture.height / 2)
    }

    fn wait_current(pane: &Pane, check: impl Fn(&Value) -> bool) -> Value {
        let mut value = Value::Null;
        pane.wait(|_| {
            if let Ok(reply) = pane.call("current_file", json!({})) {
                value = reply;
                check(&value)
            } else {
                false
            }
        });
        value
    }

    fn test_viewer(root: Option<&str>) -> Viewer {
        Viewer {
            id: format!("block:viewer-test-{}", std::process::id()),
            session_id: "session:test".into(),
            root: root.map(str::to_owned),
            tabs: Vec::new(),
            active: 0,
            message: None,
            handoff: None,
            next_tab_id: 0,
            pending_handoffs: BTreeMap::new(),
            jobs: Jobs::default(),
            text_jobs_pending: 0,
            epoch: 0,
            image_jobs: ImageJobs::new(0),
            next_image_generation: 0,
            fetch_epoch: 0,
            fetch_jobs: FetchJobs::new(0),
            next_image_stream: 0,
            images_enabled: true,
            remote_images_enabled: true,
            room: None,
            shown: true,
            closed: false,
            image_drag: None,
        }
    }

    fn temp_dir(tag: &str) -> std::path::PathBuf {
        let dir = env::temp_dir().join(format!(
            "rex-anix-viewer-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn git_run(dir: &std::path::Path, args: &[&str]) {
        let output = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn git_repo(tag: &str) -> std::path::PathBuf {
        let dir = temp_dir(tag);
        git_run(&dir, &["init", "-q", "-b", "main"]);
        git_run(&dir, &["config", "user.email", "test@example.com"]);
        git_run(&dir, &["config", "user.name", "Test"]);
        git_run(&dir, &["config", "commit.gpgsign", "false"]);
        dir
    }

    fn commit_all(dir: &std::path::Path, message: &str) {
        git_run(dir, &["add", "-A"]);
        git_run(dir, &["commit", "-q", "-m", message]);
    }

    fn mark_handoff_queued(viewer: &mut Viewer, seq: u64, index: usize) {
        let tab = &mut viewer.tabs[index];
        tab.message = None;
        tab.handoff = Some("queued".to_owned());
        let target = HandoffTarget {
            tab_id: tab.id,
            tab_index: index,
            path: tab.path.clone(),
        };
        if viewer.active == index {
            viewer.message = None;
            viewer.handoff = Some("queued".to_owned());
        }
        viewer.pending_handoffs.insert(seq, target);
    }

    #[test]
    fn reads_options_strictly() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let options: ViewerOptions =
            serde_json::from_value(json!({"root": "/work", "path": "a.txt"})).unwrap();
        assert_eq!(options.root.as_deref(), Some("/work"));
        assert_eq!(options.path.as_deref(), Some("a.txt"));
        assert!(serde_json::from_value::<ViewerOptions>(json!({"extra": true})).is_err());
    }

    #[test]
    fn advertises_viewer_claims_and_methods() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let json = <Viewer as Block>::spec().to_json();
        assert_eq!(json["name"], CREATOR);
        assert_eq!(
            json["flavors"][0]["open"],
            json!([
                {"types": ["text/*"], "rank": "default", "many": true},
                {"types": ["image/*"], "rank": "default", "many": true}
            ])
        );
        for method in [
            "open",
            "current_file",
            "show_diff",
            "line_range",
            "select_tab",
            "close_preview",
            "next_tab",
            "prev_tab",
            "handoff_diff",
        ] {
            assert!(json["api"]["methods"][method].is_object(), "{method}");
        }
        for event in ["file_changed", "diff_changed", "tabs_changed"] {
            assert!(json["api"]["events"][event].is_object(), "{event}");
        }
    }

    #[test]
    fn reads_capped_lossy_text() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("cap");
        let file = dir.join("a.txt");
        std::fs::write(&file, "héllo\r\nworld\n").unwrap();
        let read = read_file_capped(file.to_str().unwrap(), 1000).unwrap();
        assert_eq!(read.lines, ["héllo", "world", ""]);
        assert!(!read.truncated);

        let cut = read_file_capped(file.to_str().unwrap(), 2).unwrap();
        assert!(cut.truncated);
        assert_eq!(cut.bytes, 2);
        assert!(read_file_capped(dir.to_str().unwrap(), 1000).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn resolves_relative_paths_under_root() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        assert_eq!(resolve_path(Some("/r"), "a.txt"), "/r/a.txt");
        assert_eq!(resolve_path(Some("/r"), "/tmp/a.txt"), "/tmp/a.txt");
        assert_eq!(resolve_path(None, "a.txt"), "a.txt");
    }

    #[test]
    fn opens_tabs_and_dedupes_paths() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("tabs");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        let c = dir.join("md").join("notes.md");
        std::fs::create_dir_all(c.parent().unwrap()).unwrap();
        std::fs::write(&a, "alpha\n").unwrap();
        std::fs::write(&b, "beta\n").unwrap();
        std::fs::write(&c, "# Notes\n").unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        let args = json!({
            "items": [
                {"kind": "file", "path": "a.txt"},
                {"kind": "file", "path": "b.txt"},
                {"kind": "file", "path": "a.txt", "name": "again"},
                {"kind": "file", "path": c.to_str().unwrap()},
            ],
            "index": 1,
        });
        let selected = viewer.apply_open(&args).unwrap().unwrap();
        assert_eq!(selected, 1);
        assert_eq!(viewer.tabs.len(), 3);
        assert_eq!(viewer.tabs[0].name, "a.txt");
        assert_eq!(viewer.tabs[1].name, "b.txt");
        assert_eq!(viewer.tabs[1].path, b.to_str().unwrap());
        assert!(viewer.tabs[2].is_markdown());
        assert!(viewer.tabs[2].markdown);
        assert!(!viewer.tabs[0].preview);
        let payload = viewer.selection_payload();
        assert_eq!(payload["path"], b.to_str().unwrap());
        assert_eq!(payload["name"], "b.txt");
        assert_eq!(payload["kind"], "file");
        assert_eq!(payload["index"], 1);
        assert_eq!(payload["tab_count"], 3);
        assert_eq!(payload["tab_index"], 1);
        assert_eq!(payload["preview"], false);
        assert!(viewer.select_tab_plain(0));
        assert_eq!(viewer.selection_payload()["path"], a.to_str().unwrap());
        assert_eq!(viewer.step_index(1), Some(1));
        assert_eq!(viewer.step_index(-1), Some(2));
        assert!(!viewer.select_tab_plain(99));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn preview_replaces_promotes_and_open_promotes() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("preview");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        let c = dir.join("c.txt");
        for (path, text) in [(&a, "a\n"), (&b, "b\n"), (&c, "c\n")] {
            std::fs::write(path, text).unwrap();
        }
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        let item =
            |path: &std::path::Path| json!([{"kind": "file", "path": path.to_str().unwrap()}]);

        viewer
            .apply_open(&json!({"items": item(&a), "index": 0, "mode": "open"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 1);
        assert!(!viewer.tabs[0].preview);

        viewer
            .apply_open(&json!({"items": item(&b), "index": 0, "mode": "preview"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 2);
        assert!(viewer.tabs[1].preview);
        assert_eq!(viewer.active, 1);
        assert_eq!(viewer.tabs[1].path, b.to_str().unwrap());

        viewer
            .apply_open(&json!({"items": item(&c), "index": 0, "mode": "preview"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 2);
        assert!(viewer.tabs[1].preview);
        assert_eq!(viewer.tabs[1].path, c.to_str().unwrap());

        viewer
            .apply_open(&json!({"items": item(&a), "index": 0, "mode": "open"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 2);
        assert_eq!(viewer.active, 0);
        assert!(!viewer.tabs[0].preview);

        viewer
            .apply_open(&json!({"items": item(&b), "index": 0, "mode": "open"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 2);
        assert_eq!(viewer.tabs[1].path, b.to_str().unwrap());
        assert!(!viewer.tabs[1].preview);
        assert_eq!(viewer.active, 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn preview_in_new_viewer_creates_and_replaces_preview_tab() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("new-preview");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        let c = dir.join("c.txt");
        for path in [&a, &b, &c] {
            std::fs::write(path, "x\n").unwrap();
        }
        // A new Viewer created without options.path starts empty; the first
        // preview open must still create a preview tab.
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        let item =
            |path: &std::path::Path| json!([{"kind": "file", "path": path.to_str().unwrap()}]);
        viewer
            .apply_open(&json!({"items": item(&a), "index": 0, "mode": "preview"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 1);
        assert!(viewer.tabs[0].preview);
        assert_eq!(viewer.tabs[0].path, a.to_str().unwrap());
        assert_eq!(viewer.active, 0);

        // Later previews replace that preview tab.
        viewer
            .apply_open(&json!({"items": item(&b), "index": 0, "mode": "preview"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 1);
        assert!(viewer.tabs[0].preview);
        assert_eq!(viewer.tabs[0].path, b.to_str().unwrap());

        // A normal open promotes the preview tab.
        viewer
            .apply_open(&json!({"items": item(&b), "index": 0, "mode": "open"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 1);
        assert!(!viewer.tabs[0].preview);

        // The next preview opens a separate preview tab.
        viewer
            .apply_open(&json!({"items": item(&c), "index": 0, "mode": "preview"}))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 2);
        assert!(viewer.tabs[1].preview);
        assert_eq!(viewer.active, 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn close_preview_without_preview_is_noop() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("close-none");
        let file = dir.join("a.txt");
        std::fs::write(&file, "alpha\nbeta\n").unwrap();
        let rex = start_viewer();
        let pane = rex.open(
            CREATOR,
            json!({"root": dir.to_str().unwrap(), "path": file.to_str().unwrap()}),
        );
        wait_current(&pane, |current| {
            current["name"] == "a.txt" && current["loaded"] == true
        });
        let before = pane.call("current_file", json!({})).unwrap();
        let events_before = pane.events().len();
        let reply = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(reply, json!({"closed": false, "tab_count": 1}));
        let after = pane.call("current_file", json!({})).unwrap();
        assert_eq!(after, before);
        assert_eq!(pane.events().len(), events_before);
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_preview_non_active_preserves_active_tab_and_content() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("close-inactive");
        let preview = dir.join("preview.txt");
        let active = dir.join("active.txt");
        let other = dir.join("other.txt");
        std::fs::write(&preview, "preview\n").unwrap();
        let mut body = String::new();
        for index in 0..40 {
            body.push_str(&format!("line {index}\n"));
        }
        std::fs::write(&active, body).unwrap();
        std::fs::write(&other, "other\n").unwrap();

        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [{"kind": "file", "path": preview.to_str().unwrap()}],
                "index": 0,
                "mode": "preview",
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "preview.txt"
                && current["loaded"] == true
                && current["preview"] == true
        });
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "file", "path": active.to_str().unwrap()},
                    {"kind": "file", "path": other.to_str().unwrap()},
                ],
                "index": 0,
                "mode": "tabs",
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "active.txt"
                && current["loaded"] == true
                && current["tab_index"] == 1
        });
        pane.scroll(1, 10, 10);
        wait_current(&pane, |current| {
            current["name"] == "active.txt" && current["scroll"] == 3
        });
        let before = pane.call("current_file", json!({})).unwrap();
        let events_before = pane.events().len();
        let reply = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(reply, json!({"closed": true, "tab_count": 2}));
        let after = pane.call("current_file", json!({})).unwrap();
        assert_eq!(after["name"], "active.txt");
        assert_eq!(after["path"], active.to_str().unwrap());
        assert_eq!(after["tab_index"], 0);
        assert_eq!(after["tab_count"], 2);
        assert_eq!(after["scroll"], 3);
        assert_eq!(after["loaded"], true);
        assert_eq!(after["preview"], false);
        assert_eq!(after["lines"], before["lines"]);
        let events = pane.events();
        let new_events = &events[events_before..];
        let (_, tabs_payload) = new_events
            .iter()
            .rev()
            .find(|(name, _)| name == "tabs_changed")
            .expect("tabs_changed event");
        assert_eq!(tabs_payload["tab_count"], 2);
        assert_eq!(tabs_payload["tab_index"], 0);
        assert_eq!(tabs_payload["path"], active.to_str().unwrap());
        let tabs = tabs_payload["tabs"].as_array().unwrap();
        assert_eq!(tabs.len(), 2);
        assert!(tabs.iter().all(|tab| tab["preview"] == false));
        assert_eq!(tabs[0]["name"], "active.txt");
        assert_eq!(tabs[1]["name"], "other.txt");
        assert!(new_events.iter().any(|(name, payload)| {
            name == "file_changed"
                && payload["path"] == active.to_str().unwrap()
                && payload["loaded"] == true
        }));
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_preview_active_selects_valid_neighbor() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("close-active");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        let c = dir.join("c.txt");
        for (path, text) in [(&a, "a\n"), (&b, "b\n"), (&c, "c\n")] {
            std::fs::write(path, text).unwrap();
        }
        let rex = start_viewer();

        // Removing the last active preview selects the previous tab.
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "file", "path": a.to_str().unwrap()},
                    {"kind": "file", "path": b.to_str().unwrap()},
                ],
                "index": 1,
                "mode": "tabs",
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "b.txt" && current["loaded"] == true
        });
        pane.call(
            "open",
            json!({
                "items": [{"kind": "file", "path": c.to_str().unwrap()}],
                "index": 0,
                "mode": "preview",
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "c.txt"
                && current["loaded"] == true
                && current["preview"] == true
                && current["tab_index"] == 2
        });
        let reply = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(reply, json!({"closed": true, "tab_count": 2}));
        wait_current(&pane, |current| {
            current["name"] == "b.txt"
                && current["loaded"] == true
                && current["preview"] == false
                && current["tab_index"] == 1
                && current["tab_count"] == 2
        });

        // Removing an active preview before another tab keeps a valid index
        // and selects the following tab.
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [{"kind": "file", "path": a.to_str().unwrap()}],
                "index": 0,
                "mode": "preview",
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "a.txt"
                && current["loaded"] == true
                && current["preview"] == true
        });
        pane.call(
            "open",
            json!({
                "items": [{"kind": "file", "path": b.to_str().unwrap()}],
                "index": 0,
                "mode": "tabs",
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "b.txt" && current["loaded"] == true && current["tab_index"] == 1
        });
        pane.call("select_tab", json!({"index": 0})).unwrap();
        wait_current(&pane, |current| {
            current["name"] == "a.txt" && current["preview"] == true && current["tab_index"] == 0
        });
        let reply = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(reply, json!({"closed": true, "tab_count": 1}));
        wait_current(&pane, |current| {
            current["name"] == "b.txt"
                && current["loaded"] == true
                && current["preview"] == false
                && current["tab_index"] == 0
                && current["tab_count"] == 1
        });
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_preview_only_preview_leaves_zero_tabs() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("close-only");
        let file = dir.join("a.txt");
        std::fs::write(&file, "alpha\n").unwrap();
        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [{"kind": "file", "path": file.to_str().unwrap()}],
                "index": 0,
                "mode": "preview",
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "a.txt"
                && current["loaded"] == true
                && current["preview"] == true
                && current["tab_count"] == 1
        });
        let events_before = pane.events().len();
        let reply = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(reply, json!({"closed": true, "tab_count": 0}));
        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["tab_count"], 0);
        assert_eq!(current["tab_index"], -1);
        assert_eq!(current["path"], "");
        assert_eq!(current["name"], "");
        assert_eq!(current["preview"], false);
        assert_eq!(current["loaded"], false);
        assert_eq!(current["loading"], false);
        assert_eq!(current["message"], "");
        assert_eq!(current["handoff"], "");
        let events = pane.events();
        let new_events = &events[events_before..];
        assert!(new_events.iter().all(|(name, _)| name != "file_changed"));
        let (_, tabs_payload) = new_events
            .iter()
            .rev()
            .find(|(name, _)| name == "tabs_changed")
            .expect("tabs_changed event");
        assert_eq!(tabs_payload["tab_count"], 0);
        assert_eq!(tabs_payload["tab_index"], -1);
        assert_eq!(tabs_payload["tabs"], json!([]));
        let again = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(again, json!({"closed": false, "tab_count": 0}));
        assert!(pane.call("next_tab", json!({})).is_err());
        assert!(pane.call("select_tab", json!({"index": 0})).is_err());
        let screen = pane
            .call("screen", json!({"columns": 80, "rows": 24}))
            .unwrap();
        assert!(screen["lines"].is_array());
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn close_preview_clears_image_and_markdown_preview_state() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("close-rich");
        let notes = dir.join("notes.txt");
        let image = dir.join("pic.png");
        let markdown = dir.join("doc.md");
        std::fs::write(&notes, "notes\n").unwrap();
        write_png(&image, 8, 4, |_, _| [20, 120, 220]);
        std::fs::write(&markdown, "![pic](pic.png)\n").unwrap();

        let rex = start_viewer();
        let pane = rex.open(
            CREATOR,
            json!({"root": dir.to_str().unwrap(), "path": notes.to_str().unwrap()}),
        );
        wait_current(&pane, |current| {
            current["name"] == "notes.txt" && current["loaded"] == true
        });

        // Active image preview: closing returns to the loaded text tab and
        // drops the rendered picture and any pending image work.
        pane.call(
            "open",
            json!({
                "items": [{"kind": "image", "path": image.to_str().unwrap()}],
                "index": 0,
                "mode": "preview",
            }),
        )
        .unwrap();
        pane.wait(|pane| pane.picture().is_some());
        let image_current = wait_current(&pane, |current| {
            current["name"] == "pic.png"
                && current["preview"] == true
                && current["image"] == true
                && current["loaded"] == true
        });
        assert_eq!(image_current["tab_count"], 2);
        let reply = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(reply, json!({"closed": true, "tab_count": 1}));
        let after_image = wait_current(&pane, |current| {
            current["name"] == "notes.txt"
                && current["tab_index"] == 0
                && current["image"] == false
                && current["loaded"] == true
                && current["preview"] == false
        });
        assert_eq!(after_image["tab_count"], 1);
        pane.wait(|pane| pane.graphics().is_none());

        // Active Markdown preview with an inline image: closing returns to the
        // text tab and drops the image placement.
        pane.call(
            "open",
            json!({
                "items": [{"kind": "file", "path": markdown.to_str().unwrap()}],
                "index": 0,
                "mode": "preview",
            }),
        )
        .unwrap();
        pane.wait(|pane| placement_count(pane) == 1);
        let markdown_current = wait_current(&pane, |current| {
            current["name"] == "doc.md"
                && current["preview"] == true
                && current["is_markdown"] == true
                && current["loaded"] == true
        });
        assert_eq!(markdown_current["tab_count"], 2);
        let reply = pane.call("close_preview", json!({})).unwrap();
        assert_eq!(reply, json!({"closed": true, "tab_count": 1}));
        let after_markdown = wait_current(&pane, |current| {
            current["name"] == "notes.txt"
                && current["tab_index"] == 0
                && current["is_markdown"] == false
                && current["loaded"] == true
                && current["preview"] == false
        });
        assert_eq!(after_markdown["tab_count"], 1);
        pane.wait(|pane| placement_count(pane) == 0);
        pane.wait_for("notes");
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn declines_directories_and_invalid_kinds_unless_forced() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("decline");
        let file = dir.join("a.txt");
        std::fs::write(&file, "a\n").unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        let directory = json!([{"kind": "directory", "path": dir.to_str().unwrap()}]);
        assert!(
            viewer
                .apply_open(&json!({"items": directory, "index": 0}))
                .unwrap()
                .is_none()
        );
        assert!(viewer.tabs.is_empty());
        let invalid = json!([{"kind": "socket", "path": file.to_str().unwrap()}]);
        assert!(
            viewer
                .apply_open(&json!({"items": invalid, "index": 0}))
                .unwrap()
                .is_none()
        );
        assert!(
            viewer
                .apply_open(&json!({
                    "items": directory,
                    "index": 0,
                    "force": true,
                }))
                .unwrap()
                .is_some()
        );
        assert_eq!(viewer.tabs.len(), 1);
        assert_eq!(viewer.tabs[0].kind, "directory");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn line_range_and_current_file_have_expected_shapes() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("shapes");
        let file = dir.join("a.txt");
        std::fs::write(&file, "one\ntwo\nthree\nfour\n").unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        let selected = viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": file.to_str().unwrap(), "name": "renamed.txt"}],
                "index": 0,
            }))
            .unwrap()
            .unwrap();
        assert_eq!(selected, 0);
        viewer.tabs[0].lines = vec!["one".into(), "two".into(), "three".into(), "four".into()];
        viewer.tabs[0].loaded = true;
        viewer.tabs[0].bytes = 19;
        viewer.tabs[0].truncated = true;
        let range = viewer.line_range(&json!({"start": 2, "count": 2}));
        assert_eq!(range["path"], file.to_str().unwrap());
        assert_eq!(range["start"], 2);
        assert_eq!(range["end"], 3);
        assert_eq!(range["total"], 4);
        assert_eq!(
            range["lines"],
            json!([
                {"number": 2, "text": "two"},
                {"number": 3, "text": "three"},
            ])
        );
        let payload = viewer.selection_payload();
        for key in [
            "path",
            "name",
            "kind",
            "index",
            "loaded",
            "lines",
            "bytes",
            "truncated",
            "diff",
            "scroll",
            "loading",
            "error",
            "tab_count",
            "tab_index",
            "preview",
            "markdown",
        ] {
            assert!(payload.get(key).is_some(), "missing {key}");
        }
        assert_eq!(payload["name"], "renamed.txt");
        assert_eq!(payload["loaded"], true);
        assert_eq!(payload["lines"], 4);
        assert_eq!(payload["truncated"], true);
        assert_eq!(payload["bytes"], 19);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn handoff_fallback_uses_in_block_diff_on_failure() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("handoff");
        let file = dir.join("a.txt");
        std::fs::write(&file, "one\n").unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": file.to_str().unwrap()}],
                "index": 0,
            }))
            .unwrap();
        let outcome = run_handoff(
            "session:test",
            "block:test",
            "a.txt",
            file.to_str().unwrap(),
            None,
        );
        assert!(outcome["kind"].is_string());
        let failed = json!({"kind": "failed", "reason": "handoff not implemented"});
        let need_diff = viewer.handle_handoff_outcome(0, &failed);
        assert!(need_diff);
        assert!(viewer.tabs[0].diff);
        assert_eq!(viewer.handoff.as_deref(), Some("failed"));
        assert!(
            viewer
                .message
                .as_deref()
                .unwrap_or_default()
                .contains("Handoff failed")
        );

        assert!(!viewer.handle_handoff_outcome(0, &json!({"kind": "sent"})));
        assert_eq!(viewer.message.as_deref(), Some("Sent diff to ttt"));
        assert_eq!(viewer.handoff.as_deref(), Some("sent"));

        viewer.tabs[0].diff = true;
        assert!(viewer.handle_handoff_outcome(0, &json!({"kind": "no_diff"})));
        assert_eq!(
            viewer.message.as_deref(),
            Some("No diff hunks; showing diff")
        );
        assert_eq!(viewer.handoff, None);
        assert_eq!(
            viewer.tabs[0].message.as_deref(),
            Some("No diff hunks; showing diff")
        );

        viewer.tabs[0].diff = false;
        assert!(viewer.handle_handoff_outcome(0, &json!({"kind": "no_receiver"})));
        assert!(viewer.tabs[0].diff);
        assert_eq!(viewer.handoff.as_deref(), Some("no_receiver"));
        assert!(
            viewer
                .message
                .as_deref()
                .unwrap_or_default()
                .contains("No ttt receiver")
        );

        viewer.message = Some("old".into());
        assert!(!viewer.handle_handoff_outcome(0, &json!({"kind": "too_large"})));
        assert_eq!(viewer.message.as_deref(), Some("Diff too large"));
        assert_eq!(viewer.handoff, None);

        viewer.message = Some("old".into());
        assert!(
            !viewer.handle_handoff_outcome(0, &json!({"kind": "invalid", "reason": "bad patch"}))
        );
        assert_eq!(viewer.message.as_deref(), Some("Invalid diff: bad patch"));
        assert_eq!(viewer.handoff, None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn state_round_trips_tabs_and_legacy_paths() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let legacy: ViewerState = serde_json::from_value(json!({
            "path": "/tmp/a.txt",
            "scroll": 3,
            "diff": true,
        }))
        .unwrap();
        assert!(legacy.tabs.is_empty());
        assert_eq!(legacy.scroll, 3);

        let state = ViewerState {
            path: Some("/tmp/b.txt".into()),
            scroll: 2,
            diff: true,
            tabs: vec![
                TabState {
                    path: "/tmp/a.txt".into(),
                    name: "a.txt".into(),
                    kind: "file".into(),
                    scroll: 1,
                    diff: false,
                    markdown: false,
                    preview: false,
                    diff_base: None,
                    image_view: None,
                },
                TabState {
                    path: "/tmp/b.txt".into(),
                    name: "b.txt".into(),
                    kind: "file".into(),
                    scroll: 2,
                    diff: true,
                    markdown: true,
                    preview: true,
                    diff_base: Some("main".into()),
                    image_view: None,
                },
            ],
            active_tab: 1,
        };
        let json = serde_json::to_value(&state).unwrap();
        let back: ViewerState = serde_json::from_value(json).unwrap();
        assert_eq!(back, state);
        assert_eq!(back.tabs.len(), 2);
        assert!(back.tabs[1].preview);
        assert!(back.tabs[1].markdown);
        assert_eq!(back.tabs[1].diff_base.as_deref(), Some("main"));
    }

    #[test]
    fn open_item_line_scrolls_and_clamps_after_load() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("line");
        let file = dir.join("a.txt");
        std::fs::write(&file, "one\ntwo\nthree\nfour\nfive\n").unwrap();
        let path = file.to_str().unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        let args = |line: Value| {
            json!({
                "items": [{"kind": "file", "path": path, "line": line}],
                "index": 0,
            })
        };

        viewer.apply_open(&args(json!(2))).unwrap();
        assert_eq!(viewer.tabs[0].scroll, 0);
        assert_eq!(viewer.tabs[0].pending_line, Some(1));
        viewer.tabs[0].load_wanted = 1;
        let loaded = viewer.apply_load_result(jobs::JobResult {
            tag: "viewer_load",
            seq: 1,
            result: Ok(json!({
                "path": path,
                "lines": ["one", "two", "three", "four", "five"],
                "truncated": false,
                "bytes": 24,
                "markdown": null,
                "highlight": null,
            })),
        });
        assert_eq!(loaded, Some(0));
        assert_eq!(viewer.tabs[0].scroll, 1);
        assert_eq!(viewer.tabs[0].pending_line, None);
        assert_eq!(
            viewer.line_range(&json!({"start": 2, "count": 2}))["lines"][0]["text"],
            "two"
        );

        viewer.apply_open(&args(json!(5))).unwrap();
        assert_eq!(viewer.tabs[0].scroll, 4);
        viewer.apply_open(&args(json!(99))).unwrap();
        assert_eq!(viewer.tabs[0].scroll, 4);
        viewer.apply_open(&args(json!(0))).unwrap();
        assert_eq!(viewer.tabs[0].scroll, 0);
        viewer.apply_open(&args(json!(-3))).unwrap();
        assert_eq!(viewer.tabs[0].scroll, 0);
        viewer.apply_open(&args(json!("4"))).unwrap();
        assert_eq!(viewer.tabs[0].scroll, 3);
        viewer.apply_open(&args(json!("bad"))).unwrap();
        assert_eq!(viewer.tabs[0].scroll, 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn handoff_worker_error_targets_original_tab_without_switching_active() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("handoff-target");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, "one\n").unwrap();
        std::fs::write(&b, "two\n").unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": a.to_str().unwrap()}],
                "index": 0,
            }))
            .unwrap();
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": b.to_str().unwrap()}],
                "index": 0,
            }))
            .unwrap();
        assert_eq!(viewer.active, 1);
        viewer.select_tab_plain(0);
        let target = HandoffTarget {
            tab_id: viewer.tabs[0].id,
            tab_index: 0,
            path: viewer.tabs[0].path.clone(),
        };
        viewer.pending_handoffs.insert(7, target);
        viewer.tabs[0].handoff = Some("queued".into());
        viewer.handoff = Some("queued".into());
        assert!(viewer.select_tab_plain(1));
        assert_eq!(viewer.active, 1);

        let applied = viewer.apply_handoff_result(jobs::JobResult {
            tag: "viewer_handoff",
            seq: 7,
            result: Err("worker exploded".into()),
        });
        assert_eq!(applied, Some(Some(0)));
        assert_eq!(viewer.active, 1);
        assert!(viewer.tabs[0].diff);
        assert!(!viewer.tabs[1].diff);
        assert_eq!(viewer.tabs[0].handoff.as_deref(), Some("failed"));
        assert!(
            viewer.tabs[0]
                .message
                .as_deref()
                .unwrap_or_default()
                .contains("worker exploded")
        );
        assert!(viewer.tabs[1].message.is_none());
        assert!(viewer.message.is_none());
        assert!(viewer.handoff.is_none());
        let payload = viewer.selection_payload();
        assert_eq!(payload["message"], "");
        assert_eq!(payload["handoff"], "");

        assert!(viewer.select_tab_plain(0));
        assert_eq!(viewer.message, viewer.tabs[0].message);
        assert_eq!(viewer.handoff.as_deref(), Some("failed"));
        assert_eq!(viewer.active, 0);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn handoff_outcome_messages_and_missing_target() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("handoff-missing");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, "one\n").unwrap();
        std::fs::write(&b, "two\n").unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": a.to_str().unwrap()}],
                "index": 0,
            }))
            .unwrap();
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": b.to_str().unwrap()}],
                "index": 0,
            }))
            .unwrap();
        let target = HandoffTarget {
            tab_id: viewer.tabs[0].id,
            tab_index: 0,
            path: viewer.tabs[0].path.clone(),
        };
        viewer.select_tab_plain(0);
        viewer.pending_handoffs.insert(3, target.clone());
        viewer.select_tab_plain(1);
        let applied = viewer.apply_handoff_result(jobs::JobResult {
            tag: "viewer_handoff",
            seq: 3,
            result: Ok(json!({
                "tab_id": target.tab_id,
                "tab_index": 0,
                "path": target.path,
                "outcome": {"kind": "no_diff"},
            })),
        });
        assert_eq!(applied, Some(Some(0)));
        assert_eq!(viewer.active, 1);
        assert_eq!(
            viewer.tabs[0].message.as_deref(),
            Some("No diff hunks; showing diff")
        );
        assert!(viewer.tabs[0].diff);
        assert!(viewer.tabs[1].message.is_none());
        assert!(viewer.message.is_none());

        // Replacing the original tab removes its id/path identity; a late
        // result must not touch the now-active tab.
        viewer.select_tab_plain(0);
        let old_target = HandoffTarget {
            tab_id: viewer.tabs[0].id,
            tab_index: 0,
            path: viewer.tabs[0].path.clone(),
        };
        let id = viewer.next_tab_id();
        viewer.tabs[0].replace(
            id,
            b.to_str().unwrap().into(),
            "b.txt".into(),
            "file".into(),
            false,
            false,
            false,
        );
        viewer.select_tab_plain(1);
        viewer.pending_handoffs.insert(4, old_target);
        let applied = viewer.apply_handoff_result(jobs::JobResult {
            tag: "viewer_handoff",
            seq: 4,
            result: Err("late error".into()),
        });
        assert_eq!(applied, Some(None));
        assert_eq!(viewer.active, 1);
        assert!(!viewer.tabs[0].diff);
        assert!(!viewer.tabs[1].diff);
        assert!(viewer.tabs[0].message.is_none());
        assert!(viewer.tabs[1].message.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn concurrent_handoffs_clear_each_target_in_either_result_order() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        for a_first in [true, false] {
            let dir = temp_dir(if a_first {
                "handoff-order-ab"
            } else {
                "handoff-order-b"
            });
            let a = dir.join("a.txt");
            let b = dir.join("b.txt");
            std::fs::write(&a, "one\n").unwrap();
            std::fs::write(&b, "two\n").unwrap();
            let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
            viewer
                .apply_open(&json!({
                    "items": [{"kind": "file", "path": a}],
                    "index": 0,
                }))
                .unwrap();
            viewer
                .apply_open(&json!({
                    "items": [{"kind": "file", "path": b}],
                    "index": 0,
                }))
                .unwrap();
            assert_eq!(viewer.active, 1);
            viewer.select_tab_plain(0);
            mark_handoff_queued(&mut viewer, 11, 0);
            viewer.select_tab_plain(1);
            mark_handoff_queued(&mut viewer, 12, 1);
            assert_eq!(viewer.handoff.as_deref(), Some("queued"));
            assert_eq!(viewer.tabs[0].handoff.as_deref(), Some("queued"));
            assert_eq!(viewer.tabs[1].handoff.as_deref(), Some("queued"));

            let a_id = viewer.tabs[0].id;
            let a_path = viewer.tabs[0].path.clone();
            let b_id = viewer.tabs[1].id;
            let b_path = viewer.tabs[1].path.clone();
            let result_a = jobs::JobResult {
                tag: "viewer_handoff",
                seq: 11,
                result: Ok(json!({
                    "tab_id": a_id,
                    "tab_index": 0,
                    "path": a_path,
                    "outcome": {"kind": "sent"},
                })),
            };
            let result_b = jobs::JobResult {
                tag: "viewer_handoff",
                seq: 12,
                result: Ok(json!({
                    "tab_id": b_id,
                    "tab_index": 1,
                    "path": b_path,
                    "outcome": {"kind": "no_receiver"},
                })),
            };
            if a_first {
                assert_eq!(viewer.apply_handoff_result(result_a), Some(None));
                assert_eq!(viewer.tabs[0].handoff.as_deref(), Some("sent"));
                assert_eq!(viewer.tabs[0].message.as_deref(), Some("Sent diff to ttt"));
                assert_eq!(viewer.tabs[1].handoff.as_deref(), Some("queued"));
                assert_eq!(viewer.handoff.as_deref(), Some("queued"));
                assert!(!viewer.tabs[1].diff);

                assert_eq!(viewer.apply_handoff_result(result_b), Some(Some(1)));
                assert_eq!(viewer.tabs[1].handoff.as_deref(), Some("no_receiver"));
                assert!(
                    viewer.tabs[1]
                        .message
                        .as_deref()
                        .unwrap_or_default()
                        .contains("No ttt receiver")
                );
                assert!(viewer.tabs[1].diff);
                assert_eq!(viewer.handoff.as_deref(), Some("no_receiver"));
                assert!(
                    viewer
                        .message
                        .as_deref()
                        .unwrap_or_default()
                        .contains("No ttt receiver")
                );
            } else {
                assert_eq!(viewer.apply_handoff_result(result_b), Some(Some(1)));
                assert_eq!(viewer.tabs[0].handoff.as_deref(), Some("queued"));
                assert_eq!(viewer.tabs[1].handoff.as_deref(), Some("no_receiver"));
                assert!(viewer.tabs[1].diff);
                assert_eq!(viewer.handoff.as_deref(), Some("no_receiver"));

                assert_eq!(viewer.apply_handoff_result(result_a), Some(None));
                assert_eq!(viewer.tabs[0].handoff.as_deref(), Some("sent"));
                assert_eq!(viewer.tabs[0].message.as_deref(), Some("Sent diff to ttt"));
                assert!(!viewer.tabs[0].diff);
                // B stays active; A's result must not leak into the active status.
                assert_eq!(viewer.handoff.as_deref(), Some("no_receiver"));
                assert!(
                    viewer
                        .message
                        .as_deref()
                        .unwrap_or_default()
                        .contains("No ttt receiver")
                );
            }
            assert!(viewer.pending_handoffs.is_empty());
            assert!(
                viewer
                    .tabs
                    .iter()
                    .all(|tab| tab.handoff.as_deref() != Some("queued"))
            );
            assert_ne!(viewer.handoff.as_deref(), Some("queued"));
            std::fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn open_without_diff_base_key_preserves_existing_base_and_loaded_diff() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("preserve-base");
        let file = dir.join("a.txt");
        std::fs::write(&file, "a\n").unwrap();
        let path = file.to_str().unwrap();
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": path}],
                "mode": "open",
                "index": 0,
                "diff": true,
                "diff_base": "main",
            }))
            .unwrap();
        assert_eq!(viewer.tabs[0].diff_base.as_deref(), Some("main"));
        assert!(viewer.tabs[0].diff);
        viewer.tabs[0].diff_text = Some("-a\n+b\n".into());

        // Enter in Tree sends mode "open" with no diff_base and no diff key.
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": path}],
                "mode": "open",
                "index": 0,
            }))
            .unwrap();
        assert_eq!(viewer.tabs.len(), 1);
        assert_eq!(viewer.tabs[0].diff_base.as_deref(), Some("main"));
        assert!(viewer.tabs[0].diff);
        assert_eq!(viewer.tabs[0].diff_text.as_deref(), Some("-a\n+b\n"));

        // Repeating the same base keeps the loaded diff.
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": path}],
                "mode": "open",
                "index": 0,
                "diff_base": "main",
            }))
            .unwrap();
        assert_eq!(viewer.tabs[0].diff_base.as_deref(), Some("main"));
        assert_eq!(viewer.tabs[0].diff_text.as_deref(), Some("-a\n+b\n"));

        // A different base replaces the base and invalidates the loaded diff.
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": path}],
                "mode": "open",
                "index": 0,
                "diff_base": "feature",
            }))
            .unwrap();
        assert_eq!(viewer.tabs[0].diff_base.as_deref(), Some("feature"));
        assert!(viewer.tabs[0].diff);
        assert!(viewer.tabs[0].diff_text.is_none());

        // Explicit null clears the base and invalidates the diff.
        viewer.tabs[0].diff_text = Some("loaded".into());
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": path}],
                "mode": "open",
                "index": 0,
                "diff_base": null,
            }))
            .unwrap();
        assert_eq!(viewer.tabs[0].diff_base, None);
        assert!(viewer.tabs[0].diff);
        assert!(viewer.tabs[0].diff_text.is_none());

        // An empty string clears the base as well.
        viewer.tabs[0].diff_base = Some("feature".into());
        viewer.tabs[0].diff_text = Some("loaded".into());
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": path}],
                "mode": "open",
                "index": 0,
                "diff_base": "  ",
            }))
            .unwrap();
        assert_eq!(viewer.tabs[0].diff_base, None);
        assert!(viewer.tabs[0].diff_text.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn diff_base_argument_sets_new_tabs_and_preview_promotion() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = temp_dir("new-base");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        let c = dir.join("c.txt");
        let d = dir.join("d.txt");
        for path in [&a, &b, &c, &d] {
            std::fs::write(path, "x\n").unwrap();
        }
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        let open = |viewer: &mut Viewer, path: &std::path::Path, extra: Value| {
            let mut args = json!({
                "items": [{"kind": "file", "path": path.to_str().unwrap()}],
                "mode": "open",
                "index": 0,
                "diff": true,
            });
            if let (Some(args), Some(extra)) = (args.as_object_mut(), extra.as_object()) {
                for (key, value) in extra {
                    args.insert(key.clone(), value.clone());
                }
            }
            viewer.apply_open(&args).unwrap();
        };

        open(&mut viewer, &a, json!({}));
        assert_eq!(viewer.tabs[0].diff_base, None);
        open(&mut viewer, &b, json!({"diff_base": "main"}));
        assert_eq!(viewer.tabs[1].diff_base.as_deref(), Some("main"));
        open(&mut viewer, &c, json!({"diff_base": null}));
        assert_eq!(viewer.tabs[2].diff_base, None);

        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": d.to_str().unwrap()}],
                "mode": "preview",
                "index": 0,
                "diff": true,
                "diff_base": "main",
            }))
            .unwrap();
        let d_index = viewer.find_tab_by_path(d.to_str().unwrap()).unwrap();
        assert_eq!(viewer.tabs[d_index].diff_base.as_deref(), Some("main"));
        viewer.tabs[d_index].diff_text = Some("loaded".into());

        // Promoting the preview tab without diff_base preserves its state.
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": d.to_str().unwrap()}],
                "mode": "open",
                "index": 0,
            }))
            .unwrap();
        assert!(!viewer.tabs[d_index].preview);
        assert_eq!(viewer.tabs[d_index].diff_base.as_deref(), Some("main"));
        assert_eq!(viewer.tabs[d_index].diff_text.as_deref(), Some("loaded"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn branch_diff_base_shows_committed_and_deleted_files_in_viewer() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = git_repo("branch-base");
        let kept = dir.join("f.txt");
        let gone = dir.join("gone.txt");
        std::fs::write(&kept, "one\n").unwrap();
        std::fs::write(&gone, "bye\n").unwrap();
        commit_all(&dir, "base");
        git_run(&dir, &["checkout", "-q", "-b", "feature"]);
        std::fs::write(&kept, "two\n").unwrap();
        std::fs::remove_file(&gone).unwrap();
        commit_all(&dir, "feature");

        let report = git::load_status(dir.to_str().unwrap(), true).unwrap();
        assert_eq!(report.base.as_deref(), Some("main"));
        let merge_base = report.merge_base.clone().expect("merge base");
        // Default HEAD diff sees neither committed feature change nor deletion.
        let head_kept = load_diff(kept.to_str().unwrap(), None).unwrap();
        assert!(head_kept["text"].as_str().unwrap().trim().is_empty());
        let head_gone = load_diff(gone.to_str().unwrap(), None).unwrap();
        assert!(head_gone["text"].as_str().unwrap().trim().is_empty());

        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": kept}],
                "mode": "open",
                "index": 0,
                "diff": true,
                "diff_base": merge_base,
            }))
            .unwrap();
        assert_eq!(
            viewer.tabs[0].diff_base.as_deref(),
            Some(merge_base.as_str())
        );
        let value = load_diff(kept.to_str().unwrap(), viewer.tabs[0].diff_base.as_deref()).unwrap();
        assert!(value["text"].as_str().unwrap().contains("-one\n+two\n"));
        assert!(!value["parsed"]["rows"].as_array().unwrap().is_empty());

        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": gone}],
                "mode": "open",
                "index": 0,
                "diff": true,
                "diff_base": merge_base,
            }))
            .unwrap();
        let gone_tab = viewer
            .tabs
            .iter()
            .find(|tab| tab.path == gone.to_str().unwrap())
            .expect("deleted tab");
        assert_eq!(gone_tab.diff_base.as_deref(), Some(merge_base.as_str()));
        let value = load_diff(gone.to_str().unwrap(), gone_tab.diff_base.as_deref()).unwrap();
        let text = value["text"].as_str().unwrap();
        assert!(text.contains("deleted file mode"));
        assert!(text.contains("-bye\n"));
        assert!(!value["parsed"]["rows"].as_array().unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn viewer_diff_handles_untracked_binary_mode_only_and_clean_files() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let dir = git_repo("diff-kinds");
        let clean = dir.join("clean.txt");
        let bin = dir.join("bin.dat");
        let mode = dir.join("mode.sh");
        let untracked = dir.join("untracked.txt");
        let untracked_bin = dir.join("untracked.bin");
        std::fs::write(&clean, "same\n").unwrap();
        std::fs::write(&bin, [0u8, 1, 2, 3]).unwrap();
        std::fs::write(&mode, "echo hi\n").unwrap();
        commit_all(&dir, "base");
        std::fs::write(&bin, [0u8, 1, 9, 3]).unwrap();
        std::fs::write(&untracked, "hello\n").unwrap();
        std::fs::write(&untracked_bin, [0u8, 0, 1, 2]).unwrap();

        let value = load_diff(untracked.to_str().unwrap(), None).unwrap();
        assert_eq!(value["untracked"], true);
        assert!(value["text"].as_str().unwrap().contains("+hello\n"));
        assert!(!value["parsed"]["rows"].as_array().unwrap().is_empty());

        let value = load_diff(untracked_bin.to_str().unwrap(), None).unwrap();
        assert_eq!(value["binary"], true);
        assert!(value["text"].as_str().unwrap().contains("Binary files"));
        assert!(!value["parsed"]["rows"].as_array().unwrap().is_empty());

        let value = load_diff(bin.to_str().unwrap(), None).unwrap();
        assert!(value["text"].as_str().unwrap().contains("Binary files"));
        assert!(!value["parsed"]["rows"].as_array().unwrap().is_empty());

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&mode).unwrap().permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&mode, perms).unwrap();
            let value = load_diff(mode.to_str().unwrap(), None).unwrap();
            let text = value["text"].as_str().unwrap();
            assert!(text.contains("old mode"));
            assert!(text.contains("new mode"));
            assert!(!value["parsed"]["rows"].as_array().unwrap().is_empty());
        }

        let value = load_diff(clean.to_str().unwrap(), None).unwrap();
        assert_eq!(value["text"], "");
        assert_eq!(value["untracked"], false);
        assert!(value["parsed"]["rows"].as_array().unwrap().is_empty());

        // Viewer D on a no-hunk binary diff falls back to showing the in-block
        // diff instead of leaving an empty "No diff".
        let mut viewer = test_viewer(Some(dir.to_str().unwrap()));
        viewer
            .apply_open(&json!({
                "items": [{"kind": "file", "path": untracked_bin}],
                "index": 0,
            }))
            .unwrap();
        assert!(!viewer.tabs[0].diff);
        assert!(viewer.handle_handoff_outcome(0, &json!({"kind": "no_diff"})));
        assert!(viewer.tabs[0].diff);
        let fallback = load_diff(
            untracked_bin.to_str().unwrap(),
            viewer.tabs[0].diff_base.as_deref(),
        )
        .unwrap();
        assert!(fallback["text"].as_str().unwrap().contains("Binary files"));
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn opens_png_with_picture_content_blank_and_screen_text() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-open");
        let file = dir.join("shape.png");
        write_png(&file, 8, 4, |_, _| [200, 10, 20]);
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| pane.picture().is_some());

        let picture = pane.picture().unwrap();
        let rect = rex_block::ratatui::layout::Rect::new(0, 1, 80, 22);
        assert_eq!(picture.area, rect);
        assert_eq!((picture.width, picture.height), (640, 352));
        assert_eq!(center_pixel(&picture), [200, 10, 20]);
        // A corner is the checkerboard background around the fitted image.
        let corner = picture_pixel(&picture, 0, 0);
        assert!(
            corner == [0x20, 0x20, 0x20] || corner == [0x30, 0x30, 0x30],
            "{corner:?}"
        );

        let text = pane.text();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 24, "{text}");
        assert!(lines[0].contains("Viewer"), "{}", lines[0]);
        assert!(lines[0].contains("[image"), "{}", lines[0]);
        for line in &lines[1..23] {
            assert!(line.trim().is_empty(), "content not blank: {line:?}");
        }
        assert!(lines[23].contains("zoom"), "{}", lines[23]);
        assert!(lines[23].contains("8x4"), "{}", lines[23]);

        let screen = pane
            .call("screen", json!({"columns": 80, "rows": 24}))
            .unwrap();
        let screen_lines: Vec<String> =
            serde_json::from_value(screen["lines"].clone()).unwrap();
        assert!(
            screen_lines.iter().any(|line| line.contains("Image:")),
            "{screen_lines:?}"
        );
        assert!(
            screen_lines.iter().any(|line| line.contains("8x4")),
            "{screen_lines:?}"
        );
        assert!(
            screen_lines.iter().any(|line| line.contains("File:")),
            "{screen_lines:?}"
        );
        assert!(
            screen_lines.iter().any(|line| line.contains("View:")),
            "{screen_lines:?}"
        );

        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["image"], true);
        assert_eq!(current["kind"], "image");
        assert_eq!(current["loaded"], true);
        assert_eq!(current["loading"], false);
        assert_eq!(current["error"], "");
        assert_eq!(current["width"], 8);
        assert_eq!(current["height"], 4);
        assert_eq!(current["format"], "png");
        assert_eq!(current["frames"], 1);
        assert_eq!(current["animated"], false);
        assert_eq!(current["zoom"], 1.0);
        assert_eq!(current["angle"], 0);
        assert_eq!(current["paused"], false);
        assert_eq!(current["rendered"], true);
        let range = pane
            .call("line_range", json!({"start": 1, "count": 10}))
            .unwrap();
        assert_eq!(range["total"], 0);
        assert_eq!(range["lines"], json!([]));
        assert!(pane.call("handoff_diff", json!({})).is_err());
        let _ = rex;
    }

    #[test]
    fn image_keys_zoom_pan_rotate_and_fit_update_picture() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-keys");
        let file = dir.join("bars.png");
        write_png(&file, 8, 4, |x, _| {
            if x < 4 {
                [255, 0, 0]
            } else {
                [0, 0, 255]
            }
        });
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| pane.picture().is_some());
        let base = pane.picture().unwrap();

        pane.key("+");
        pane.wait(|pane| pane.picture().is_some_and(|pic| pic != base));
        let current = pane.call("current_file", json!({})).unwrap();
        assert!(current["zoom"].as_f64().unwrap() > 1.0, "{current}");

        let zoomed = pane.picture().unwrap();
        let before_pan = current["center_x"].as_f64().unwrap();
        pane.key("arrow_right");
        pane.wait(|pane| pane.picture().is_some_and(|pic| pic != zoomed));
        let current = pane.call("current_file", json!({})).unwrap();
        assert!(
            current["center_x"].as_f64().unwrap() > before_pan,
            "{current}"
        );

        let panned = pane.picture().unwrap();
        pane.key("r");
        pane.wait(|pane| pane.picture().is_some_and(|pic| pic != panned));
        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["angle"], 90);

        pane.key("R");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["angle"] == 0)
        });

        pane.key("-");
        pane.key("-");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["zoom"].as_f64().unwrap() < 1.0)
        });
        pane.key("f");
        pane.wait(|pane| {
            pane.call("current_file", json!({})).is_ok_and(|current| {
                current["zoom"] == 1.0
                    && current["angle"] == 0
                    && current["center_x"] == 0.5
                    && current["center_y"] == 0.5
            })
        });
        pane.wait(|pane| pane.picture().is_some_and(|pic| pic == base));
        assert_eq!(
            pane.call("current_file", json!({})).unwrap()["paused"],
            false
        );
        let _ = rex;
    }

    #[test]
    fn bad_image_with_image_extension_shows_error_and_text_still_opens() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-error");
        let bad = dir.join("broken.png");
        std::fs::write(&bad, "this is not an image\n").unwrap();
        let text = dir.join("plain.txt");
        std::fs::write(&text, "plain words\n").unwrap();
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &bad);
        pane.wait(|pane| pane.text().contains("Image error:"));
        assert!(pane.picture().is_none());
        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["image"], true);
        assert_eq!(current["loaded"], true);
        assert!(!current["error"].as_str().unwrap().is_empty());
        let screen = pane
            .call("screen", json!({"columns": 80, "rows": 24}))
            .unwrap();
        let screen_lines: Vec<String> =
            serde_json::from_value(screen["lines"].clone()).unwrap();
        assert!(
            screen_lines
                .iter()
                .any(|line| line.contains("Image error:")),
            "{screen_lines:?}"
        );
        assert!(
            screen_lines.iter().any(|line| line.contains("broken.png")),
            "{screen_lines:?}"
        );

        let text_pane = rex.open(CREATOR, json!({"path": text.to_str().unwrap()}));
        text_pane.wait_for("plain words");
        let current = text_pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["image"], false);
        assert_eq!(current["kind"], "file");
        assert_eq!(current["lines"], 2);
        assert!(text_pane.picture().is_none());
        let _ = rex;
    }

    #[test]
    fn resize_resubmits_picture_for_new_content_area() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-resize");
        let file = dir.join("resize.png");
        write_png(&file, 8, 4, |_, _| [30, 200, 90]);
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| pane.picture().is_some());
        let start = pane.picture().unwrap();
        assert_eq!(
            start.area,
            rex_block::ratatui::layout::Rect::new(0, 1, 80, 22)
        );
        assert_eq!((start.width, start.height), (640, 352));

        pane.resize(40, 12);
        pane.wait(|pane| {
            pane.picture().is_some_and(|pic| {
                pic.width == 320
                    && pic.height == 160
                    && pic.area == rex_block::ratatui::layout::Rect::new(0, 1, 40, 10)
            })
        });
        let resized = pane.picture().unwrap();
        assert_eq!(center_pixel(&resized), [30, 200, 90]);
        assert!(pane.text().lines().nth(11).unwrap().contains("zoom"));
        let _ = rex;
    }

    #[test]
    fn animated_gif_advances_frames_and_pauses_resumes_by_key_visibility() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-anim");
        let file = dir.join("anim.gif");
        write_gif(&file, &[([255, 0, 0], 500), ([0, 0, 255], 500)]);
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| {
            pane.picture()
                .is_some_and(|pic| center_pixel(&pic) == [255, 0, 0])
        });
        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["frames"], 2);
        assert_eq!(current["animated"], true);
        pane.wait(|pane| {
            pane.picture()
                .is_some_and(|pic| center_pixel(&pic) == [0, 0, 255])
        });

        pane.key("space");
        pane.wait(|pane| {
            pane.call("current_file", json!({})).is_ok_and(|current| current["paused"] == true)
        });
        let frame = pane.call("current_file", json!({})).unwrap()["frame"].clone();
        let frozen = center_pixel(&pane.picture().unwrap());
        std::thread::sleep(std::time::Duration::from_millis(700));
        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["frame"], frame);
        assert_eq!(center_pixel(&pane.picture().unwrap()), frozen);

        pane.key("space");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["paused"] == false && current["frame"] != frame)
        });

        // Hiding the pane pauses animation; showing it again resumes playback.
        pane.hide();
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let current = pane.call("current_file", json!({})).unwrap();
            if current["auto_hidden"] == true {
                break;
            }
            assert!(Instant::now() < deadline, "auto_hidden never set: {current}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let frame = pane.call("current_file", json!({})).unwrap()["frame"].clone();
        std::thread::sleep(std::time::Duration::from_millis(700));
        assert_eq!(
            pane.call("current_file", json!({})).unwrap()["frame"],
            frame
        );
        pane.view();
        pane.wait(|pane| pane.picture().is_some());
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["auto_hidden"] == false && current["frame"] != frame)
        });
        let _ = rex;
    }

    #[test]
    fn closing_and_undoing_pane_pauses_and_resumes_animation() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-close");
        let file = dir.join("close.gif");
        write_gif(&file, &[([10, 200, 10], 500), ([200, 10, 200], 500)]);
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| pane.picture().is_some());
        pane.key("space");
        pane.wait(|pane| {
            pane.call("current_file", json!({})).is_ok_and(|current| current["paused"] == true)
        });
        pane.key("space");
        pane.wait(|pane| {
            pane.call("current_file", json!({})).is_ok_and(|current| current["paused"] == false)
        });

        pane.close();
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let current = pane.call("current_file", json!({})).unwrap();
            if current["auto_hidden"] == true {
                break;
            }
            assert!(Instant::now() < deadline, "auto_hidden never set: {current}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let frame = pane.call("current_file", json!({})).unwrap()["frame"].clone();
        std::thread::sleep(std::time::Duration::from_millis(700));
        assert_eq!(
            pane.call("current_file", json!({})).unwrap()["frame"],
            frame
        );
        pane.undo_close();
        let deadline = Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let current = pane.call("current_file", json!({})).unwrap();
            if current["auto_hidden"] == false && current["frame"] != frame {
                break;
            }
            assert!(Instant::now() < deadline, "did not resume: {current}");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = rex;
    }

    #[test]
    fn inactive_image_tab_pauses_animation_and_switching_back_resumes() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-tabs");
        let gif = dir.join("tabs.gif");
        let text = dir.join("notes.txt");
        write_gif(&gif, &[([255, 120, 0], 500), ([0, 120, 255], 500)]);
        std::fs::write(&text, "notes\n").unwrap();
        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({}));
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "file", "path": gif.to_str().unwrap()},
                    {"kind": "file", "path": text.to_str().unwrap()}
                ],
                "index": 0,
            }),
        )
        .unwrap();
        pane.wait(|pane| pane.picture().is_some());
        let picture = pane.picture().unwrap();
        assert_eq!(
            picture.area,
            rex_block::ratatui::layout::Rect::new(0, 2, 80, 21)
        );
        assert_eq!((picture.width, picture.height), (640, 336));

        pane.key("2");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["tab_index"] == 1 && current["image"] == false)
        });
        pane.wait(|pane| pane.picture().is_none());
        pane.wait_for("notes");
        std::thread::sleep(std::time::Duration::from_millis(700));
        assert!(pane.picture().is_none());

        pane.key("1");
        let current = wait_current(&pane, |current| {
            current["tab_index"] == 0
                && current["image"] == true
                && current["rendered"] == true
                && current["frame"] == 0
        });
        assert_eq!(
            current["frame"], 0,
            "returning to an inactive tab must start from frame 0"
        );
        wait_current(&pane, |current| {
            current["tab_index"] == 0
                && current["rendered"] == true
                && current["frame"] != 0
        });
        let _ = rex;
    }

    #[test]
    fn ctrl_r_reloads_image_and_ctrl_r_key_name_changes_rendered_data() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-reload");
        let file = dir.join("reload.png");
        write_png(&file, 8, 4, |_, _| [250, 0, 0]);
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| {
            pane.picture()
                .is_some_and(|pic| center_pixel(&pic) == [250, 0, 0])
        });
        pane.key("r");
        pane.wait(|pane| {
            pane.call("current_file", json!({})).is_ok_and(|current| current["angle"] == 90)
        });
        write_png(&file, 5, 5, |_, _| [0, 250, 0]);
        pane.key("ctrl+r");
        pane.wait(|pane| {
            pane.picture()
                .is_some_and(|pic| center_pixel(&pic) == [0, 250, 0])
        });
        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["width"], 5);
        assert_eq!(current["height"], 5);
        assert_eq!(current["error"], "");
        assert_eq!(current["loaded"], true);
        let _ = rex;
    }

    #[test]
    fn image_view_state_round_trips_without_pixels() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let legacy: TabState = serde_json::from_value(json!({
            "path": "/tmp/a.png",
            "kind": "image",
        }))
        .unwrap();
        assert_eq!(legacy.image_view, None);

        let state = ViewerState {
            path: Some("/tmp/a.png".into()),
            scroll: 0,
            diff: false,
            tabs: vec![TabState {
                path: "/tmp/a.png".into(),
                name: "a.png".into(),
                kind: "image".into(),
                scroll: 0,
                diff: false,
                markdown: false,
                preview: false,
                diff_base: None,
                image_view: Some(ImageViewState {
                    zoom: 2.5,
                    center_x: 0.25,
                    center_y: 0.75,
                    angle: 90,
                }),
            }],
            active_tab: 0,
        };
        let json = serde_json::to_value(&state).unwrap();
        let text = serde_json::to_string(&json).unwrap();
        assert!(!text.contains("rgb"), "{text}");
        assert!(!text.contains("pixels"), "{text}");
        let back: ViewerState = serde_json::from_value(json).unwrap();
        assert_eq!(back, state);
        let view = back.tabs[0].image_view.unwrap();
        assert_eq!(view.zoom, 2.5);
        assert_eq!(view.center_x, 0.25);
        assert_eq!(view.center_y, 0.75);
        assert_eq!(view.angle, 90);
    }

    #[test]
    fn restart_restores_image_tab_and_view_transform() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-restart");
        let file = dir.join("restart.png");
        write_png(&file, 8, 4, |_, _| [90, 40, 220]);
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| pane.picture().is_some());
        pane.key("+");
        pane.key("r");
        pane.wait(|pane| {
            pane.call("current_file", json!({})).is_ok_and(|current| {
                current["zoom"].as_f64().unwrap() > 1.0 && current["angle"] == 90
            })
        });
        rex.restart();
        pane.wait(|pane| {
            pane.picture().is_some_and(|pic| {
                center_pixel(&pic) == [90, 40, 220]
                    && pic.area == rex_block::ratatui::layout::Rect::new(0, 1, 80, 22)
                    && (pic.width, pic.height) == (640, 352)
            })
        });
        let current = pane.call("current_file", json!({})).unwrap();
        assert_eq!(current["image"], true);
        assert_eq!(current["angle"], 90);
        assert!(current["zoom"].as_f64().unwrap() > 1.0, "{current}");
    }

    #[test]
    fn tiny_room_drops_picture_without_panic_and_resize_back_restores_it() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("image-tiny");
        let file = dir.join("tiny.png");
        write_png(&file, 8, 4, |_, _| [120, 80, 40]);
        let rex = start_viewer();
        let pane = open_image_pane(&rex, &file);
        pane.wait(|pane| pane.picture().is_some());

        pane.resize(80, 2);
        pane.wait(|pane| pane.picture().is_none());
        let text = pane.text();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines[0].contains("Viewer"), "{text}");
        assert!(lines[1].contains("zoom"), "{text}");

        pane.resize(80, 24);
        pane.wait(|pane| {
            pane.picture().is_some_and(|pic| {
                pic.area == rex_block::ratatui::layout::Rect::new(0, 1, 80, 22)
            })
        });
        let _ = rex;
    }

    #[test]
    fn viewer_options_image_defaults_env_parsers_and_schema() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let defaults = ViewerOptions::default();
        assert!(defaults.images);
        assert!(defaults.remote_images);
        let from_empty: ViewerOptions = serde_json::from_value(json!({})).unwrap();
        assert!(from_empty.images);
        assert!(from_empty.remote_images);
        let disabled: ViewerOptions =
            serde_json::from_value(json!({"images": false, "remote_images": false})).unwrap();
        assert!(!disabled.images);
        assert!(!disabled.remote_images);
        assert!(serde_json::from_value::<ViewerOptions>(json!({"images": "yes"})).is_err());
        assert!(serde_json::from_value::<ViewerOptions>(json!({"extra": true})).is_err());

        for disabled in ["0", "false", "FALSE", " False ", "no", "NO", "off", " Off\n"] {
            assert!(!images_enabled_with(true, Some(disabled)), "{disabled:?}");
            assert!(!remote_images_enabled_with(true, Some(disabled)), "{disabled:?}");
        }
        for enabled in [None, Some(""), Some("1"), Some("true"), Some("on"), Some("yes"), Some("2")] {
            assert!(images_enabled_with(true, enabled), "{enabled:?}");
            assert!(remote_images_enabled_with(true, enabled), "{enabled:?}");
        }
        // The option false always wins over any environment value.
        assert!(!images_enabled_with(false, None));
        assert!(!images_enabled_with(false, Some("1")));
        assert!(!remote_images_enabled_with(false, None));
        assert!(!remote_images_enabled_with(false, Some("true")));

        let schema = <Viewer as Block>::spec().to_json();
        let properties = &schema["flavors"][0]["options_schema"]["properties"];
        assert_eq!(properties["images"]["type"], "boolean");
        assert_eq!(properties["images"]["default"], true);
        assert!(
            properties["images"]["description"]
                .as_str()
                .unwrap()
                .contains("REX_ANIX_IMAGES")
        );
        assert_eq!(properties["remote_images"]["type"], "boolean");
        assert_eq!(properties["remote_images"]["default"], true);
        assert!(
            properties["remote_images"]["description"]
                .as_str()
                .unwrap()
                .contains("REX_ANIX_REMOTE_IMAGES")
        );
    }

    #[test]
    fn markdown_local_png_placeholder_becomes_ready_graphic_with_alpha() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-local");
        let image = dir.join("shape.png");
        write_rgba_png(&image, 16, 16, |x, _| {
            if x < 8 {
                [255, 0, 0, 128]
            } else {
                [0, 0, 255, 255]
            }
        });
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![pic](shape.png)\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| placement_count(pane) == 1);
        let graphics = pane.graphics().unwrap();
        assert_eq!(graphics.images.len(), 1);
        assert_eq!(graphics.placements.len(), 1);
        let seen = &graphics.images[0];
        assert_eq!((seen.width, seen.height), (16, 16));
        assert_eq!(seen.rgba.len(), 16 * 16 * 4);
        assert_eq!(&seen.rgba[0..4], &[255, 0, 0, 128]);
        let right = (8 * 4) as usize;
        assert_eq!(&seen.rgba[right..right + 4], &[0, 0, 255, 255]);
        let placement = &graphics.placements[0];
        assert_eq!(placement.area, rex_block::ratatui::layout::Rect::new(1, 1, 2, 1));
        assert_eq!(placement.z, -1);
        assert_eq!(placement.image, seen.id);

        let lines = screen_lines(&pane);
        assert!(
            lines.iter().any(|line| line.contains("[image: pic — 16x16 png]")),
            "{lines:?}"
        );
        let _ = rex;
    }

    #[test]
    fn markdown_two_images_have_non_overlapping_placements() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-two");
        write_png(&dir.join("a.png"), 16, 16, |_, _| [220, 20, 20]);
        write_png(&dir.join("b.png"), 16, 16, |_, _| [20, 20, 220]);
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![a](a.png)\n\n![b](b.png)\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| placement_count(pane) == 2);
        let graphics = pane.graphics().unwrap();
        assert_eq!(graphics.images.len(), 2);
        let mut areas: Vec<_> = graphics
            .placements
            .iter()
            .map(|placement| placement.area)
            .collect();
        areas.sort_by_key(|area| area.y);
        assert_eq!(areas[0], rex_block::ratatui::layout::Rect::new(1, 1, 2, 1));
        assert_eq!(areas[1], rex_block::ratatui::layout::Rect::new(1, 3, 2, 1));
        assert!(areas[0].bottom() <= areas[1].top());
        for placement in &graphics.placements {
            let image = graphics
                .images
                .iter()
                .find(|image| image.id == placement.image)
                .unwrap();
            assert_eq!((image.width, image.height), (16, 16));
            assert_eq!(image.rgba.len(), 16 * 16 * 4);
        }
        let _ = rex;
    }

    #[test]
    fn markdown_scroll_moves_placement_without_upload_and_scroll_out_removes_it() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-scroll");
        write_png(&dir.join("shape.png"), 16, 16, |_, _| [10, 200, 10]);
        let markdown = dir.join("doc.md");
        let mut text = String::from("line one\n\nline two\n\nline three\n\n![pic](shape.png)\n\n");
        for index in 0..30 {
            text.push_str(&format!("end {index}\n\n"));
        }
        std::fs::write(&markdown, text).unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            pane.graphics().is_some_and(|graphics| {
                graphics.placements.len() == 1
                    && graphics.placements[0].area
                        == rex_block::ratatui::layout::Rect::new(1, 7, 2, 1)
            })
        });
        let before = pane.graphics().unwrap();
        let image_id = before.images[0].id;
        let uploads = upload_count(&pane);

        pane.key("j");
        pane.wait(|pane| {
            pane.graphics().is_some_and(|graphics| {
                graphics.placements.len() == 1
                    && graphics.placements[0].area
                        == rex_block::ratatui::layout::Rect::new(1, 6, 2, 1)
            })
        });
        let moved = pane.graphics().unwrap();
        assert_eq!(moved.images.len(), 1);
        assert_eq!(moved.images[0].id, image_id);
        assert_eq!(moved.images[0].rgba, before.images[0].rgba);
        assert_eq!(upload_count(&pane), uploads, "scroll must not reupload image");

        pane.key("G");
        pane.wait(|pane| {
            pane.graphics()
                .is_none_or(|graphics| graphics.placements.is_empty())
        });
        let end = pane.graphics();
        assert!(end.is_none_or(|graphics| graphics.placements.is_empty()));
        let _ = rex;
    }

    #[test]
    fn markdown_resize_changes_layout_and_box() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-resize");
        write_png(&dir.join("big.png"), 320, 320, |_, _| [40, 90, 180]);
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![big](big.png)\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            pane.graphics().is_some_and(|graphics| {
                graphics.placements.len() == 1
                    && graphics.placements[0].area
                        == rex_block::ratatui::layout::Rect::new(1, 1, 40, 20)
                    && graphics.images.len() == 1
                    && (graphics.images[0].width, graphics.images[0].height) == (320, 320)
            })
        });

        pane.resize(40, 12);
        pane.wait(|pane| {
            pane.graphics().is_some_and(|graphics| {
                graphics.placements.len() == 1
                    && graphics.placements[0].area
                        == rex_block::ratatui::layout::Rect::new(1, 1, 22, 11)
                    && graphics.images.len() == 1
                    && (graphics.images[0].width, graphics.images[0].height) == (176, 176)
            })
        });
        let _ = rex;
    }

    #[test]
    fn markdown_missing_image_shows_error_placeholder() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-missing");
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![missing](nope.png)\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            let text = pane.text();
            text.contains("[image: missing — ") && text.contains("nope.png")
        });
        assert!(pane.graphics().is_none());
        let _ = rex;
    }

    #[test]
    fn markdown_images_false_shows_text_placeholder_only() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-images-off");
        write_png(&dir.join("shape.png"), 16, 16, |_, _| [1, 2, 3]);
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![pic](shape.png)\n").unwrap();
        let rex = start_viewer();
        let pane = rex.open(
            CREATOR,
            json!({
                "root": dir.to_str().unwrap(),
                "path": markdown.to_str().unwrap(),
                "images": false,
            }),
        );
        pane.wait_for("[image: pic]");
        std::thread::sleep(std::time::Duration::from_millis(150));
        let text = pane.text();
        assert!(text.contains("[image: pic]"), "{text}");
        assert!(!text.contains("16x16"), "{text}");
        assert!(pane.graphics().is_none());
        assert_eq!(upload_count(&pane), 0);
        let _ = rex;
    }

    #[test]
    fn remote_images_false_shows_reason_while_local_image_works() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-remote-off");
        write_png(&dir.join("local.png"), 16, 16, |_, _| [200, 100, 50]);
        let markdown = dir.join("doc.md");
        std::fs::write(
            &markdown,
            "![local](local.png)\n\n![remote](https://example.com/pic.png?token=secret)\n",
        )
        .unwrap();
        let rex = start_viewer();
        let pane = rex.open(
            CREATOR,
            json!({
                "root": dir.to_str().unwrap(),
                "path": markdown.to_str().unwrap(),
                "remote_images": false,
            }),
        );
        pane.wait(|pane| placement_count(pane) == 1);
        pane.wait_for("remote images disabled");
        let text = pane.text();
        assert!(
            text.contains("[image: remote — remote images disabled]"),
            "{text}"
        );
        assert!(!text.contains("secret"), "{text}");
        let graphics = pane.graphics().unwrap();
        assert_eq!(graphics.images.len(), 1);
        assert_eq!(graphics.placements.len(), 1);
        let _ = rex;
    }

    #[test]
    fn markdown_remote_image_fetches_loopback_and_renders_graphic() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = EnvGuard::set("REX_ANIX_REMOTE_IMAGES", "1");
        let dir = temp_dir("md-remote-loopback");
        let png = dir.join("pic.png");
        write_png(&png, 16, 16, |_, _| [220, 40, 60]);
        let server = LoopbackPngServer::start(std::fs::read(&png).unwrap());
        let markdown = dir.join("remote.md");
        std::fs::write(&markdown, format!("![remote]({})\n", server.url)).unwrap();

        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| placement_count(pane) == 1);
        let graphics = pane.graphics().unwrap();
        assert_eq!(graphics.images.len(), 1);
        assert_eq!(graphics.placements.len(), 1);
        let placement = &graphics.placements[0];
        assert_eq!(
            placement.area,
            rex_block::ratatui::layout::Rect::new(1, 1, 2, 1)
        );
        assert_eq!(placement.z, -1);
        let image = &graphics.images[0];
        assert_eq!((image.width, image.height), (16, 16));
        assert_eq!(image.rgba.len(), 16 * 16 * 4);
        assert_eq!(&image.rgba[0..4], &[220, 40, 60, 255]);
        let lines = screen_lines(&pane);
        assert!(
            lines
                .iter()
                .any(|line| line.contains("[image: remote — 16x16 png]")),
            "{lines:?}"
        );
        assert!(server.hits() >= 1);
        assert_eq!(server.finish(), 1, "remote image must be fetched once");
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_remote_disabled_option_and_env_do_not_fetch_loopback() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-remote-off-loopback");
        let png = dir.join("pic.png");
        write_png(&png, 16, 16, |_, _| [30, 160, 210]);
        let server = LoopbackPngServer::start(std::fs::read(&png).unwrap());
        let markdown = dir.join("remote.md");
        std::fs::write(&markdown, format!("![remote]({})\n", server.url)).unwrap();
        let rex = start_viewer();

        {
            let _env = EnvGuard::set("REX_ANIX_REMOTE_IMAGES", "1");
            let pane = rex.open(
                CREATOR,
                json!({
                    "root": dir.to_str().unwrap(),
                    "path": markdown.to_str().unwrap(),
                    "remote_images": false,
                }),
            );
            pane.wait_for("[image: remote — remote images disabled]");
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert_eq!(server.hits(), 0, "option false must not fetch");
            assert!(pane.graphics().is_none());
        }
        {
            let _env = EnvGuard::set("REX_ANIX_REMOTE_IMAGES", "0");
            let pane = rex.open(
                CREATOR,
                json!({
                    "root": dir.to_str().unwrap(),
                    "path": markdown.to_str().unwrap(),
                }),
            );
            pane.wait_for("[image: remote — remote images disabled]");
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert_eq!(server.hits(), 0, "env disabled must not fetch");
            assert!(pane.graphics().is_none());
        }
        assert_eq!(server.finish(), 0);
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn assert_disabled_remote_stays_unfetched(
        pane: &Pane,
        server: &LoopbackPngServer,
        label: &str,
        step: &str,
    ) {
        pane.wait_for("[image: remote — remote images disabled]");
        std::thread::sleep(std::time::Duration::from_millis(80));
        assert_eq!(
            server.hits(),
            0,
            "{label} {step}: remote opt-out bypassed"
        );
        assert!(
            pane.graphics().is_none(),
            "{label} {step}: unexpected graphic"
        );
    }

    #[test]
    fn markdown_remote_disabled_stays_disabled_across_view_changes() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-remote-off-toggles");
        let png = dir.join("pic.png");
        write_png(&png, 16, 16, |_, _| [30, 160, 210]);
        let server = LoopbackPngServer::start(std::fs::read(&png).unwrap());
        let markdown = dir.join("remote.md");
        let notes = dir.join("notes.txt");
        std::fs::write(&markdown, format!("![remote]({})\n", server.url)).unwrap();
        std::fs::write(&notes, "notes body\n").unwrap();
        let rex = start_viewer();

        for (label, remote_images, env) in [
            ("option", Some(false), "1"),
            ("env", None, "0"),
        ] {
            let _env = EnvGuard::set("REX_ANIX_REMOTE_IMAGES", env);
            let mut options = json!({"root": dir.to_str().unwrap()});
            if let Some(remote_images) = remote_images {
                options["remote_images"] = json!(remote_images);
            }
            let pane = rex.open(CREATOR, options);
            pane.call(
                "open",
                json!({
                    "items": [
                        {"kind": "file", "path": markdown.to_str().unwrap()},
                        {"kind": "file", "path": notes.to_str().unwrap()},
                    ],
                    "index": 0,
                }),
            )
            .unwrap();
            assert_disabled_remote_stays_unfetched(&pane, &server, label, "initial");

            pane.key("m");
            wait_current(&pane, |current| current["markdown"] == false);
            pane.key("m");
            wait_current(&pane, |current| current["markdown"] == true);
            assert_disabled_remote_stays_unfetched(
                &pane,
                &server,
                label,
                "markdown toggle",
            );

            pane.key("d");
            wait_current(&pane, |current| current["diff"] == true);
            pane.key("d");
            wait_current(&pane, |current| current["diff"] == false);
            assert_disabled_remote_stays_unfetched(&pane, &server, label, "diff toggle");

            pane.key("2");
            wait_current(&pane, |current| current["tab_index"] == 1);
            pane.wait_for("notes body");
            pane.key("1");
            wait_current(&pane, |current| current["tab_index"] == 0);
            assert_disabled_remote_stays_unfetched(&pane, &server, label, "tab switch");
        }
        assert_eq!(server.finish(), 0);
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_malformed_remote_url_redacts_credentials() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _env = EnvGuard::set("REX_ANIX_REMOTE_IMAGES", "1");
        let dir = temp_dir("md-remote-bad-url");
        let markdown = dir.join("doc.md");
        std::fs::write(
            &markdown,
            "![bad](http://user:secret@example.com:bad/path?token=leak#frag)\n",
        )
        .unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            let text = pane.text();
            text.contains("[image: bad — ") && text.contains("http://example.com:bad/path")
        });
        let text = pane.text();
        for secret in ["user", "secret", "token", "leak", "frag"] {
            assert!(!text.contains(secret), "{text}");
        }
        assert!(pane.graphics().is_none());
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_unsupported_sources_stay_redacted_after_view_changes() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-unsupported-redact");
        let markdown = dir.join("remote.md");
        let notes = dir.join("notes.txt");
        let data_payload = "QUJD".repeat(1024);
        std::fs::write(
            &markdown,
            format!(
                "![ftp](ftp://user:secret@example.com/a.png)\n\n![data](data:image/png;base64,{data_payload})\n"
            ),
        )
        .unwrap();
        std::fs::write(&notes, "notes body\n").unwrap();
        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "file", "path": markdown.to_str().unwrap()},
                    {"kind": "file", "path": notes.to_str().unwrap()},
                ],
                "index": 0,
            }),
        )
        .unwrap();
        let assert_safe = |pane: &Pane, step: &str| {
            pane.wait_for("[image: ftp — ftp://example.com/a.png: unsupported image scheme]");
            pane.wait_for("[image: data — data:<redacted>: unsupported image scheme]");
            let text = pane.text();
            for secret in ["user", "secret", "base64", "image/png", "QUJD"] {
                assert!(!text.contains(secret), "{step}: {text}");
            }
            assert!(pane.graphics().is_none(), "{step}: unexpected graphic");
        };
        assert_safe(&pane, "initial");

        pane.key("m");
        wait_current(&pane, |current| current["markdown"] == false);
        pane.key("m");
        wait_current(&pane, |current| current["markdown"] == true);
        assert_safe(&pane, "markdown toggle");

        pane.key("d");
        wait_current(&pane, |current| current["diff"] == true);
        pane.key("d");
        wait_current(&pane, |current| current["diff"] == false);
        assert_safe(&pane, "diff toggle");

        pane.key("2");
        wait_current(&pane, |current| current["tab_index"] == 1);
        pane.wait_for("notes body");
        pane.key("1");
        wait_current(&pane, |current| current["tab_index"] == 0);
        assert_safe(&pane, "tab switch");

        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_reload_restarts_image_state_and_renders_new_bytes() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-reload");
        let image = dir.join("shape.png");
        write_rgba_png(&image, 16, 16, |_, _| [255, 0, 0, 255]);
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![pic](shape.png)\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            pane.graphics().is_some_and(|graphics| {
                graphics.placements.len() == 1
                    && graphics.images.len() == 1
                    && &graphics.images[0].rgba[0..4] == &[255, 0, 0, 255]
            })
        });
        let uploads = upload_count(&pane);
        std::thread::sleep(std::time::Duration::from_millis(20));
        write_rgba_png(&image, 16, 16, |_, _| [0, 0, 255, 255]);
        pane.key("r");
        pane.wait(|pane| {
            pane.graphics().is_some_and(|graphics| {
                graphics.placements.len() == 1
                    && graphics.images.len() == 1
                    && &graphics.images[0].rgba[0..4] == &[0, 0, 255, 255]
            })
        });
        assert!(upload_count(&pane) > uploads, "reload must re-render image");
        let _ = rex;
    }

    #[test]
    fn inactive_markdown_tab_drops_images_and_rerenders_on_return() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-tabs");
        write_png(&dir.join("shape.png"), 16, 16, |_, _| [180, 60, 220]);
        let markdown = dir.join("doc.md");
        let text = dir.join("notes.txt");
        std::fs::write(&markdown, "![pic](shape.png)\n").unwrap();
        std::fs::write(&text, "notes body\n").unwrap();
        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "file", "path": markdown.to_str().unwrap()},
                    {"kind": "file", "path": text.to_str().unwrap()}
                ],
                "index": 0,
            }),
        )
        .unwrap();
        pane.wait(|pane| placement_count(pane) == 1);
        let uploads = upload_count(&pane);
        pane.key("2");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["tab_index"] == 1)
        });
        pane.wait_for("notes body");
        pane.wait(|pane| pane.graphics().is_none());
        pane.key("1");
        pane.wait(|pane| placement_count(pane) == 1);
        assert!(
            upload_count(&pane) > uploads,
            "returning to markdown must re-render dropped image"
        );
        let _ = rex;
    }

    #[test]
    fn markdown_budget_evicts_lru_and_rerenders_when_visible_again() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-budget");
        let mut markdown = String::new();
        for index in 0..11u8 {
            let file = dir.join(format!("i{index}.png"));
            write_png(&file, 16, 16, move |_, _| [index * 20, 40, 240 - index * 20]);
            markdown.push_str(&format!("![i{index}](i{index}.png)\n\n"));
        }
        let doc = dir.join("doc.md");
        std::fs::write(&doc, markdown).unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &doc);
        pane.wait(|pane| placement_count(pane) == 8);
        let uploads_at_top = upload_count(&pane);
        assert!(uploads_at_top >= 8);

        pane.key("G");
        pane.wait(|pane| {
            placement_count(pane) == 1 && upload_count(pane) > uploads_at_top
        });
        let uploads_at_bottom = upload_count(&pane);

        pane.key("g");
        pane.wait(|pane| {
            placement_count(pane) == 8 && upload_count(pane) > uploads_at_bottom
        });
        let _ = rex;
    }

    #[test]
    fn deactivate_image_tab_drops_pixels_and_requests_but_keeps_view() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let mut tab = image_tab::ImageTab::new(image_tab::ImageView::default());
        let meta = imaging::Meta {
            format: "png".into(),
            width: 4,
            height: 4,
            frames: 1,
            animated: false,
            bytes: 20,
        };
        let view = ViewSpec {
            width: 4,
            height: 4,
            zoom: 1.0,
            center_x: 0.5,
            center_y: 0.5,
            angle: 0,
            background: imaging::Background::Checkerboard,
        };
        tab.status = image_tab::ImageStatus::Ready;
        tab.meta = Some(meta.clone());
        tab.rendered = Some(std::sync::Arc::new(imaging::Rendered {
            meta,
            frames: std::sync::Arc::new(Vec::new()),
            width: 4,
            height: 4,
        }));
        tab.rendered_view = Some(view.clone());
        tab.requested = Some(image_tab::ImageRequest {
            generation: 3,
            seq: 9,
            view,
        });
        tab.frame = 2;
        tab.view.zoom = 2.0;
        tab.view.angle = 90;
        tab.next_frame_due = Some(Instant::now());
        tab.retry_due = Some(Instant::now());

        deactivate_image_tab(&mut tab);
        assert!(matches!(tab.status, image_tab::ImageStatus::Loading));
        assert!(tab.meta.is_none());
        assert!(tab.rendered.is_none());
        assert!(tab.rendered_view.is_none());
        assert!(tab.requested.is_none());
        assert_eq!(tab.frame, 0);
        assert!(tab.next_frame_due.is_none());
        assert!(tab.retry_due.is_none());
        assert_eq!(tab.view.zoom, 2.0);
        assert_eq!(tab.view.angle, 90);
    }

    #[test]
    fn image_render_queue_full_defers_as_transient_retry_without_error() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let mut viewer = test_viewer(None);
        let tab = Tab::fresh(
            1,
            "/tmp/picture.png".into(),
            "picture.png".into(),
            "image".into(),
            0,
            false,
            false,
            false,
        );
        viewer.tabs.push(tab);
        viewer.active = 0;
        let due = Instant::now() + imaging::POLL;
        viewer.defer_image_render_retry(0, 7, due);
        {
            let tab = &viewer.tabs[0];
            let img = tab.image.as_ref().unwrap();
            assert!(matches!(img.status, image_tab::ImageStatus::Loading));
            assert!(img.error().is_none());
            assert!(img.rendered.is_none());
            assert!(img.requested.is_none());
            assert_eq!(img.generation, 7);
            assert_eq!(img.retry_due, Some(due));
            assert!(!tab.loaded);
            assert!(tab.load_error.is_none());
        }
        let payload = viewer.selection_payload();
        assert_eq!(payload["error"], "");
        assert_eq!(payload["loading"], true);
        assert_eq!(payload["rendered"], false);

        // With an old frame, the Ready status and pixels are retained while
        // the retry is deferred.
        let meta = imaging::Meta {
            format: "png".into(),
            width: 4,
            height: 4,
            frames: 1,
            animated: false,
            bytes: 20,
        };
        let view = ViewSpec {
            width: 4,
            height: 4,
            zoom: 1.0,
            center_x: 0.5,
            center_y: 0.5,
            angle: 0,
            background: imaging::Background::Checkerboard,
        };
        let rendered = std::sync::Arc::new(imaging::Rendered {
            meta,
            frames: std::sync::Arc::new(Vec::new()),
            width: 4,
            height: 4,
        });
        {
            let tab = &mut viewer.tabs[0];
            tab.loaded = true;
            tab.image.as_mut().unwrap().set_rendered(rendered, view);
        }
        let due = Instant::now() + imaging::POLL;
        viewer.defer_image_render_retry(0, 8, due);
        let tab = &viewer.tabs[0];
        let img = tab.image.as_ref().unwrap();
        assert!(matches!(img.status, image_tab::ImageStatus::Ready));
        assert!(img.error().is_none());
        assert!(img.rendered.is_some());
        assert!(img.requested.is_none());
        assert_eq!(img.generation, 8);
        assert_eq!(img.retry_due, Some(due));
        assert!(tab.loaded);
    }

    #[test]
    fn mouse_clicks_tab_bar_with_unicode_widths_and_wheel_scrolls_tabs() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("mouse-tabs");
        let text = dir.join("a.txt");
        let unicode = dir.join("笔记.txt");
        let shape = dir.join("shape.png");
        let markdown = dir.join("doc.md");
        let mut text_body = String::new();
        for index in 0..40 {
            text_body.push_str(&format!("line {index}\n"));
        }
        std::fs::write(&text, text_body).unwrap();
        std::fs::write(&unicode, "unicode tab\n").unwrap();
        write_png(&shape, 16, 16, |_, _| [10, 200, 100]);
        let mut md_body = String::from("![pic](shape.png)\n\n");
        for index in 0..30 {
            md_body.push_str(&format!("end {index}\n\n"));
        }
        std::fs::write(&markdown, md_body).unwrap();

        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "file", "path": text.to_str().unwrap()},
                    {"kind": "file", "path": unicode.to_str().unwrap()},
                    {"kind": "file", "path": markdown.to_str().unwrap()},
                ],
                "mode": "tabs",
                "index": 0,
            }),
        )
        .unwrap();
        wait_current(&pane, |current| {
            current["name"] == "a.txt" && current["loaded"] == true
        });

        let width = |label: &str| -> u16 {
            u16::try_from(rex_block::ratatui::text::Span::raw(label).width()).unwrap()
        };
        let tab0 = width(" [1]*a.txt ");
        let tab1 = width(" [2] 笔记.txt ");
        // Click the unicode-named middle tab using display-width geometry.
        pane.click(tab0 + 2, 1);
        wait_current(&pane, |current| {
            current["name"] == "笔记.txt" && current["tab_index"] == 1
        });
        // Click the third tab after the wide unicode label.
        pane.click(tab0 + tab1 + 2, 1);
        wait_current(&pane, |current| {
            current["name"] == "doc.md"
                && current["tab_index"] == 2
                && current["is_markdown"] == true
        });
        pane.wait(|pane| placement_count(pane) == 1);
        // The last cell of the unicode label belongs to that tab.
        pane.click(tab0 + tab1 - 1, 1);
        wait_current(&pane, |current| current["name"] == "笔记.txt");
        // Back to the markdown tab; wheel down then up scrolls by 3 and keeps
        // inline image sync working.
        pane.click(tab0 + tab1 + 2, 1);
        wait_current(&pane, |current| current["name"] == "doc.md");
        pane.wait(|pane| placement_count(pane) == 1);
        pane.scroll(1, 10, 10);
        wait_current(&pane, |current| {
            current["scroll"] == 3 && current["name"] == "doc.md"
        });
        pane.wait(|pane| placement_count(pane) == 0);
        pane.scroll(-1, 10, 10);
        wait_current(&pane, |current| current["scroll"] == 0);
        pane.wait(|pane| placement_count(pane) == 1);

        // Text tab: wheel up/down scrolls by 3 through scroll_by.
        pane.click(1, 1);
        wait_current(&pane, |current| {
            current["name"] == "a.txt" && current["loaded"] == true
        });
        pane.scroll(1, 10, 10);
        wait_current(&pane, |current| current["scroll"] == 3);
        pane.scroll(-1, 10, 10);
        wait_current(&pane, |current| current["scroll"] == 0);

        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn mouse_wheel_zooms_image_and_drag_pans_only_active_image_content() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("mouse-image");
        let image = dir.join("pic.png");
        let notes = dir.join("notes.txt");
        write_png(&image, 8, 4, |_, _| [30, 80, 200]);
        let mut body = String::new();
        for index in 0..40 {
            body.push_str(&format!("note {index}\n"));
        }
        std::fs::write(&notes, body).unwrap();

        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "image", "path": image.to_str().unwrap()},
                    {"kind": "file", "path": notes.to_str().unwrap()},
                ],
                "mode": "tabs",
                "index": 0,
            }),
        )
        .unwrap();
        pane.wait(|pane| pane.picture().is_some());
        let start = pane.call("current_file", json!({})).unwrap();
        assert_eq!(start["image"], true);
        assert_eq!(start["name"], "pic.png");
        assert_eq!(start["zoom"], 1.0);

        // Wheel up zooms out by 1/ZOOM_STEP; wheel down zooms in.
        pane.scroll(-1, 10, 10);
        let out = wait_current(&pane, |current| {
            current["zoom"].as_f64().unwrap() < 0.999
        });
        let out_zoom = out["zoom"].as_f64().unwrap();
        assert!((out_zoom - 0.8).abs() < 1e-3, "{out}");
        pane.scroll(1, 10, 10);
        let back = wait_current(&pane, |current| {
            current["zoom"].as_f64().unwrap() > out_zoom
        });
        assert!(
            (back["zoom"].as_f64().unwrap() - 1.0).abs() < 1e-3,
            "{back}"
        );

        // A drag on the status row (outside content) is ignored; a drag inside
        // image content pans by the cell delta.
        pane.drag(10, 23, 14, 23);
        pane.drag(20, 10, 22, 10);
        let panned = wait_current(&pane, |current| {
            current["center_x"].as_f64().unwrap() < 0.5
        });
        assert!(
            (panned["center_x"].as_f64().unwrap() - 0.3).abs() < 1e-3,
            "{panned}"
        );
        assert!(
            (panned["center_y"].as_f64().unwrap() - 0.5).abs() < 1e-3,
            "{panned}"
        );

        // Release ended the drag: a hover Move does not pan, and the next
        // drag starts fresh from its press position.
        pane.point(30, 10);
        pane.drag(20, 10, 21, 10);
        let panned_again = wait_current(&pane, |current| {
            (current["center_x"].as_f64().unwrap() - 0.2).abs() < 1e-3
        });
        assert!(
            (panned_again["center_x"].as_f64().unwrap() - 0.2).abs() < 1e-3,
            "{panned_again}"
        );

        // Drag and wheel on a text tab scroll it, and dragging there leaves the
        // image tab's pan/zoom unchanged when switching back.
        let notes_x = rex_block::ratatui::text::Span::raw(" [1]*pic.png ").width() as u16 + 2;
        pane.click(notes_x, 1);
        wait_current(&pane, |current| {
            current["name"] == "notes.txt"
                && current["image"] == false
                && current["loaded"] == true
        });
        pane.drag(10, 3, 14, 6);
        pane.scroll(1, 10, 5);
        wait_current(&pane, |current| current["scroll"] == 3);
        pane.click(1, 1);
        let restored = wait_current(&pane, |current| {
            current["name"] == "pic.png" && current["image"] == true
        });
        assert!(
            (restored["center_x"].as_f64().unwrap() - 0.2).abs() < 1e-3,
            "{restored}"
        );
        assert!(
            (restored["center_y"].as_f64().unwrap() - 0.5).abs() < 1e-3,
            "{restored}"
        );
        assert!(
            (restored["zoom"].as_f64().unwrap() - 1.0).abs() < 1e-3,
            "{restored}"
        );
        pane.wait(|pane| pane.picture().is_some());

        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_animated_gif_advances_uploads_and_pauses_when_hidden() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-anim-hidden");
        let gif = dir.join("anim.gif");
        write_gif_sized(
            &gif,
            16,
            16,
            &[
                ([255, 0, 0], 300),
                ([0, 255, 0], 300),
                ([0, 0, 255], 300),
            ],
        );
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![anim](anim.gif)\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            placement_count(pane) == 1
                && first_graphics_pixel(pane) == Some([255, 0, 0, 255])
        });
        let uploads_initial = upload_count(&pane);
        pane.wait(|pane| first_graphics_pixel(pane) == Some([0, 255, 0, 255]));
        assert!(
            upload_count(&pane) > uploads_initial,
            "frame advance must upload the new frame"
        );
        let graphics = pane.graphics().unwrap();
        assert_eq!(graphics.images.len(), 1);
        assert_eq!(graphics.placements.len(), 1);
        assert_eq!((graphics.images[0].width, graphics.images[0].height), (16, 16));
        assert_eq!(graphics.images[0].rgba.len(), 16 * 16 * 4);
        let placement = &graphics.placements[0];
        assert_eq!(
            placement.area,
            rex_block::ratatui::layout::Rect::new(1, 1, 2, 1)
        );
        assert_eq!(placement.image, graphics.images[0].id);
        assert_eq!(placement.z, -1);
        pane.wait(|pane| first_graphics_pixel(pane) == Some([0, 0, 255, 255]));

        // Hiding the pane pauses the frame timer. If frames kept advancing
        // while hidden, two steps would have moved blue to green.
        pane.hide();
        wait_auto_hidden(&pane, true);
        std::thread::sleep(std::time::Duration::from_millis(700));
        pane.view();
        pane.wait(|pane| placement_count(pane) == 1);
        assert_eq!(first_graphics_pixel(&pane), Some([0, 0, 255, 255]));
        let uploads_after_show = upload_count(&pane);
        pane.wait(|pane| first_graphics_pixel(pane) != Some([0, 0, 255, 255]));
        assert!(
            upload_count(&pane) > uploads_after_show,
            "showing the pane must resume frame updates"
        );
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_animated_gif_pauses_when_closed_and_resumes_on_undo() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-anim-closed");
        let gif = dir.join("anim.gif");
        write_gif_sized(
            &gif,
            16,
            16,
            &[
                ([255, 0, 0], 800),
                ([0, 255, 0], 800),
                ([0, 0, 255], 800),
            ],
        );
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![anim](anim.gif)\n\ntext after\n\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| first_graphics_pixel(pane) == Some([255, 0, 0, 255]));
        pane.close();
        wait_auto_hidden(&pane, true);
        std::thread::sleep(std::time::Duration::from_millis(900));
        pane.undo_close();
        wait_auto_hidden(&pane, false);
        let drawings_before_key = pane.drawings();
        pane.key("G");
        pane.wait(|pane| pane.drawings() > drawings_before_key);
        assert_eq!(
            first_graphics_pixel(&pane),
            Some([255, 0, 0, 255]),
            "closed pane must not advance frames"
        );
        pane.key("g");
        pane.wait(|pane| placement_count(pane) == 1);
        pane.wait(|pane| first_graphics_pixel(pane) != Some([255, 0, 0, 255]));
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_animated_gif_partial_visibility_does_not_advance_or_upload() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-anim-partial");
        let gif = dir.join("tall.gif");
        write_gif_sized(
            &gif,
            16,
            32,
            &[
                ([255, 0, 0], 300),
                ([0, 255, 0], 300),
                ([0, 0, 255], 300),
            ],
        );
        let markdown = dir.join("doc.md");
        std::fs::write(
            &markdown,
            "![anim](tall.gif)\n\nline one\n\nline two\n\nline three\n\n",
        )
        .unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            placement_count(pane) == 1
                && first_graphics_pixel(pane) == Some([255, 0, 0, 255])
        });
        pane.key("j");
        pane.wait(|pane| {
            pane.graphics().is_some_and(|graphics| {
                graphics.placements.is_empty() && graphics.images.len() == 1
            })
        });
        let uploads_partial = upload_count(&pane);
        assert_eq!(first_graphics_pixel(&pane), Some([255, 0, 0, 255]));
        std::thread::sleep(std::time::Duration::from_millis(700));
        assert_eq!(
            upload_count(&pane),
            uploads_partial,
            "partially visible animated image must not advance or upload frames"
        );
        assert_eq!(first_graphics_pixel(&pane), Some([255, 0, 0, 255]));
        pane.key("k");
        pane.wait(|pane| placement_count(pane) == 1);
        pane.wait(|pane| first_graphics_pixel(pane) != Some([255, 0, 0, 255]));
        assert!(
            upload_count(&pane) > uploads_partial,
            "fully visible animated image must resume advancing"
        );
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_animated_gif_pauses_on_inactive_tab_and_rerenders_on_return() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-anim-tabs");
        let gif = dir.join("anim.gif");
        write_gif_sized(
            &gif,
            16,
            16,
            &[
                ([255, 0, 0], 300),
                ([0, 255, 0], 300),
                ([0, 0, 255], 300),
            ],
        );
        let markdown = dir.join("doc.md");
        let text = dir.join("notes.txt");
        std::fs::write(&markdown, "![anim](anim.gif)\n").unwrap();
        std::fs::write(&text, "notes\n").unwrap();
        let rex = start_viewer();
        let pane = rex.open(CREATOR, json!({"root": dir.to_str().unwrap()}));
        pane.call(
            "open",
            json!({
                "items": [
                    {"kind": "file", "path": markdown.to_str().unwrap()},
                    {"kind": "file", "path": text.to_str().unwrap()}
                ],
                "index": 0,
            }),
        )
        .unwrap();
        pane.wait(|pane| {
            placement_count(pane) == 1
                && first_graphics_pixel(pane) == Some([255, 0, 0, 255])
        });
        let uploads_before_switch = upload_count(&pane);
        pane.key("2");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["tab_index"] == 1 && current["image"] == false)
        });
        pane.wait_for("notes");
        pane.wait(|pane| pane.graphics().is_none());
        std::thread::sleep(std::time::Duration::from_millis(700));
        pane.key("1");
        pane.wait(|pane| {
            pane.call("current_file", json!({}))
                .is_ok_and(|current| current["tab_index"] == 0)
        });
        pane.wait(|pane| {
            placement_count(pane) == 1
                && first_graphics_pixel(pane) == Some([255, 0, 0, 255])
        });
        assert!(
            upload_count(&pane) > uploads_before_switch,
            "returning to the tab must re-render the dropped animated image"
        );
        pane.wait(|pane| first_graphics_pixel(pane) != Some([255, 0, 0, 255]));
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn markdown_static_image_stays_still_without_frame_timers() {
        let _worker = crate::imaging::test_support::worker_test_guard();
        let _guard = IMAGE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = temp_dir("md-static-timer");
        write_png(&dir.join("still.png"), 16, 16, |_, _| [20, 200, 120]);
        let markdown = dir.join("doc.md");
        std::fs::write(&markdown, "![still](still.png)\n").unwrap();
        let rex = start_viewer();
        let pane = open_markdown_pane(&rex, &dir, &markdown);
        pane.wait(|pane| {
            placement_count(pane) == 1
                && first_graphics_pixel(pane) == Some([20, 200, 120, 255])
        });
        let uploads = upload_count(&pane);
        std::thread::sleep(std::time::Duration::from_millis(400));
        assert_eq!(upload_count(&pane), uploads);
        assert_eq!(first_graphics_pixel(&pane), Some([20, 200, 120, 255]));
        let _ = rex;
        let _ = std::fs::remove_dir_all(&dir);
    }
