use super::*;
use axum::http::Request;
use http_body_util::BodyExt;

struct Fixture {
    dir: tempfile::TempDir,
    app: Shared,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let ui = dir.path().join("ui");
    std::fs::create_dir_all(ui.join("static")).unwrap();
    std::fs::write(ui.join("index.html"), "<html>hi</html>").unwrap();
    std::fs::write(ui.join("static/app.js"), "// js").unwrap();
    let app = AppState::new(Paths {
        ui_dir: ui,
        data_dir: dir.path().join("data"),
        default_recordings_dir: dir.path().join("rec"),
        engine_binary: dir.path().join("no-such-engine.exe").to_string_lossy().into_owned(),
        speech_binary: dir.path().join("no-such-program.exe").to_string_lossy().into_owned(),
        autostart_exe: None,
    });
    Fixture { dir, app }
}

async fn call(app: &Shared, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Vec<u8>) {
    let mut req = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(v) => {
            req = req.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let resp = router(app.clone()).oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    (status, resp.into_body().collect().await.unwrap().to_bytes().to_vec())
}

async fn call_json(app: &Shared, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
    let (s, b) = call(app, method, uri, body).await;
    (s, serde_json::from_slice(&b).unwrap_or(Value::Null))
}

#[tokio::test]
async fn other_websites_cannot_use_the_local_page() {
    let f = fixture();
    let get = |uri: &'static str, method: &'static str, headers: &'static [(&'static str, &'static str)]| {
        let app = f.app.clone();
        async move {
            let mut req = Request::builder().method(method).uri(uri);
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            local_router(app).oneshot(req.body(Body::empty()).unwrap()).await.unwrap()
        }
    };
    const PC: (&str, &str) = ("host", "127.0.0.1:5050");
    let cancel = "/api/transcription/download/cancel";

    // the app's own page, the address typed by hand, and a link to the page
    for (uri, method, headers) in [
        ("/", "GET", &[PC][..]),
        ("/", "GET", &[PC, ("sec-fetch-site", "cross-site")]),
        ("/api/station", "GET", &[("host", "localhost:5050"), ("sec-fetch-site", "same-origin")]),
        ("/api/station", "GET", &[PC, ("sec-fetch-site", "none")]),
        (cancel, "POST", &[PC, ("origin", "http://127.0.0.1:5050"), ("sec-fetch-site", "same-origin")]),
    ] {
        let res = get(uri, method, headers).await;
        assert_eq!(res.status(), StatusCode::OK, "{method} {uri} {headers:?}");
        assert_eq!(res.headers()["x-frame-options"], "DENY");
    }

    // another name pointed at this PC, another site, another program's page on this PC
    for (uri, method, headers) in [
        ("/", "GET", &[("host", "evil.example:5050")][..]),
        ("/api/station", "GET", &[("host", "evil.example:5050"), ("origin", "http://evil.example:5050"), ("sec-fetch-site", "same-origin")]),
        ("/api/station", "GET", &[]),
        (cancel, "POST", &[PC, ("origin", "https://evil.example")]),
        (cancel, "POST", &[PC, ("origin", "null")]),
        (cancel, "POST", &[PC, ("origin", "http://127.0.0.1:8080"), ("sec-fetch-site", "same-site")]),
        ("/audio/145.400/x.mp3", "GET", &[PC, ("sec-fetch-site", "cross-site")]),
    ] {
        assert_eq!(get(uri, method, headers).await.status(), StatusCode::FORBIDDEN, "{method} {uri} {headers:?}");
    }
}

fn two_repeaters() -> Value {
    json!({
        "frequencies": [
            {"mhz": 145.4, "name": "Repeater A"},
            {"mhz": 145.2, "name": "Repeater B", "squelch": 6}
        ],
        "nets": [{"name": "Morning net", "mhz": 145.4, "start": "07:00", "end": "08:00"}]
    })
}

#[tokio::test]
async fn serves_ui() {
    let f = fixture();
    assert_eq!(call(&f.app, "GET", "/", None).await, (StatusCode::OK, b"<html>hi</html>".to_vec()));
    assert_eq!(call(&f.app, "GET", "/static/app.js", None).await.0, StatusCode::OK);
}

#[tokio::test]
async fn station_starts_empty_with_defaults() {
    let f = fixture();
    let (s, v) = call_json(&f.app, "GET", "/api/station", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["station"]["frequencies"], json!([]));
    assert_eq!(v["station"]["recording"]["net_join_sec"], 60.0);
    assert_eq!(v["station"]["settings"]["retention_days"], 90);
    assert_eq!(v["autostart_available"], false);
    assert!(v["ctcss_tones"].as_array().unwrap().len() >= 50);
}

#[tokio::test]
async fn station_is_validated_saved_and_reloaded() {
    let f = fixture();
    let (s, v) = call_json(&f.app, "PUT", "/api/station", Some(two_repeaters())).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let id = v["station"]["frequencies"][0]["id"].as_str().unwrap().to_string();
    assert!(!id.is_empty(), "ids are filled in");
    assert_eq!(v["station"]["frequencies"][1]["squelch"], 6);
    assert_eq!(v["station"]["frequencies"][0]["squelch"], 5, "missing fields get defaults");

    let again = AppState::new(f.app.paths.clone());
    assert_eq!(again.station().frequencies[0].id, id, "persisted to station.json");

    let mut bad = two_repeaters();
    bad["frequencies"][1]["mhz"] = json!(150.0);
    let (s, v) = call_json(&f.app, "PUT", "/api/station", Some(bad)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(v["error"].as_str().unwrap().contains("too far"), "{v}");
    assert_eq!(f.app.station().frequencies[1].mhz, 145.2, "a rejected station is not saved");
}

#[tokio::test]
async fn autostart_needs_the_installed_app() {
    let f = fixture();
    let (s, v) = call_json(&f.app, "PUT", "/api/station", Some(json!({"settings": {"autostart": true}}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(v["error"].as_str().unwrap().contains("installed app"));
}

#[tokio::test]
async fn plan_endpoint() {
    let f = fixture();
    let (_, v) = call_json(&f.app, "POST", "/api/plan", Some(json!({"mhz": [145.2, 145.4]}))).await;
    assert_eq!(v["plan"]["centre_mhz"], 145.3);
    assert_eq!(v["plan"]["fits"], json!(["good", "good"]));
    let (_, v) = call_json(&f.app, "POST", "/api/plan", Some(json!({"mhz": []}))).await;
    assert_eq!(v["plan"], Value::Null);
}

#[tokio::test]
async fn status_and_recording_switch() {
    let f = fixture();
    let (_, v) = call_json(&f.app, "GET", "/api/status", None).await;
    assert_eq!(v["state"], "setup");
    assert_eq!(v["recording_enabled"], true);

    call_json(&f.app, "PUT", "/api/station", Some(two_repeaters())).await;
    let (_, v) = call_json(&f.app, "GET", "/api/status", None).await;
    assert_eq!(v["state"], "waiting", "engine not running yet");
    assert_eq!(v["frequencies"][1]["port"], 17301);
    assert_eq!(v["frequencies"][0]["on_air"], false);
    assert_eq!(v["plan"]["centre_mhz"], 145.3);
    assert_eq!(v["recordings_dir_exists"], true, "created when the station is saved");

    call_json(&f.app, "POST", "/api/recording", Some(json!({"enabled": false}))).await;
    let (_, v) = call_json(&f.app, "GET", "/api/status", None).await;
    assert_eq!(v["recording_enabled"], false);
    assert_eq!(v["state"], "waiting", "the engine still runs (here: would run) with recording off");
    assert!(!AppState::new(f.app.paths.clone()).recording_enabled(), "persisted");
}

#[tokio::test]
async fn supervisor_reports_a_missing_engine() {
    let f = fixture();
    call_json(&f.app, "PUT", "/api/station", Some(two_repeaters())).await;
    let app = f.app.clone();
    tokio::task::spawn_blocking(move || supervisor::tick(&app, chrono::Local::now().naive_local())).await.unwrap();
    let (_, v) = call_json(&f.app, "GET", "/api/status", None).await;
    assert_eq!(v["state"], "waiting");
    assert!(v["problem"].as_str().unwrap().contains("Could not start"), "{v}");
    let conf = std::fs::read_to_string(f.dir.path().join("data/engine.conf")).unwrap();
    assert!(conf.contains("centerfreq = 145.3;"), "{conf}");
    assert!(conf.contains("type = \"file\""), "{conf}");
    assert!(f.dir.path().join("rec/Nets").is_dir());
}

#[tokio::test]
async fn recording_off_keeps_the_engine_for_listening() {
    let f = fixture();
    call_json(&f.app, "PUT", "/api/station", Some(two_repeaters())).await;
    call_json(&f.app, "POST", "/api/recording", Some(json!({"enabled": false}))).await;
    let app = f.app.clone();
    tokio::task::spawn_blocking(move || supervisor::tick(&app, chrono::Local::now().naive_local())).await.unwrap();
    let conf = std::fs::read_to_string(f.dir.path().join("data/engine.conf")).unwrap();
    assert!(!conf.contains("type = \"file\""), "{conf}");
    assert!(conf.contains("udp_stream"), "{conf}");
    assert!(conf.contains("spectrum = {"), "{conf}");
}

#[tokio::test]
async fn recordings_list_serve_delete() {
    let f = fixture();
    let clip = f.dir.path().join("rec/145.400/2026/11/12/145.400_20261112_070201.mp3");
    std::fs::create_dir_all(clip.parent().unwrap()).unwrap();
    std::fs::write(&clip, b"ID3").unwrap();
    std::fs::write(clip.with_file_name("145.400_20261112_070201.segments.tsv"), "start_sec\tend_sec\tstart_unix\tstart_utc\tfrequency_hz\n0.000\t2.000\t1794431093.0\tx\t145400000\n").unwrap();

    let (_, v) = call_json(&f.app, "GET", "/api/recordings", None).await;
    let recs = v["recordings"].as_array().unwrap();
    assert_eq!(recs.len(), 1);
    assert_eq!(recs[0]["freq"], "145.400");
    assert_eq!(recs[0]["duration_sec"], 2.0);
    let (_, v) = call_json(&f.app, "GET", "/api/recordings?from=1794431094", None).await;
    assert_eq!(v["recordings"].as_array().unwrap().len(), 0);

    let path = "145.400/2026/11/12/145.400_20261112_070201.mp3";
    assert_eq!(call(&f.app, "GET", &format!("/audio/{path}"), None).await, (StatusCode::OK, b"ID3".to_vec()));
    assert_eq!(call(&f.app, "GET", "/audio/..%2F..%2Fsecret", None).await.0, StatusCode::FORBIDDEN);
    assert_eq!(call(&f.app, "DELETE", &format!("/api/recordings/{path}"), None).await.0, StatusCode::OK);
    assert!(!clip.exists());
    assert!(!clip.with_file_name("145.400_20261112_070201.segments.tsv").exists());
    assert_eq!(call(&f.app, "DELETE", &format!("/api/recordings/{path}"), None).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn live_port_must_be_in_range() {
    let f = fixture();
    assert_eq!(call(&f.app, "GET", "/api/live/80/chunk", None).await.0, StatusCode::BAD_REQUEST);
}

async fn remote_call(app: &Shared, method: &str, uri: &str, cookie: Option<&str>, body: Option<Value>) -> (StatusCode, Option<String>, Value) {
    let mut req = Request::builder().method(method).uri(uri);
    if let Some(c) = cookie {
        req = req.header("cookie", c);
    }
    let body = match body {
        Some(v) => {
            req = req.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let resp = remote::remote_router(app.clone()).oneshot(req.body(body).unwrap()).await.unwrap();
    let status = resp.status();
    let set_cookie = resp.headers().get("set-cookie").and_then(|v| v.to_str().ok()).map(|v| v.split(';').next().unwrap().to_string());
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, set_cookie, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[test]
fn passwords_are_salted_and_checked() {
    let a = remote::hash_password("hunter22");
    let b = remote::hash_password("hunter22");
    assert_ne!(a, b, "a new salt each time");
    assert!(remote::verify_password(&a, "hunter22"));
    assert!(!remote::verify_password(&a, "hunter23"));
    assert!(!remote::verify_password("", "hunter22"));
}

#[tokio::test]
async fn other_devices_need_the_password() {
    let f = fixture();
    call_json(&f.app, "PUT", "/api/station", Some(two_repeaters())).await;
    let (s, _) = call_json(&f.app, "POST", "/api/remote/password", Some(json!({"password": "abc"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "too short");
    let (s, v) = call_json(&f.app, "POST", "/api/remote/password", Some(json!({"password": "secret-pw"}))).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["has_password"], true);
    assert!(!std::fs::read_to_string(f.dir.path().join("data/remote.json")).unwrap().contains("secret-pw"), "only the hash is stored");

    let (s, _, _) = remote_call(&f.app, "GET", "/api/status", None, None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, _, _) = remote_call(&f.app, "GET", "/", None, None).await;
    assert_eq!(s, StatusCode::SEE_OTHER, "pages go to the sign-in page");
    let (s, _, _) = remote_call(&f.app, "GET", "/login", None, None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, cookie, _) = remote_call(&f.app, "POST", "/api/login", None, Some(json!({"password": "wrong"}))).await;
    assert_eq!((s, cookie), (StatusCode::UNAUTHORIZED, None));

    let (s, cookie, _) = remote_call(&f.app, "POST", "/api/login", None, Some(json!({"password": "secret-pw"}))).await;
    assert_eq!(s, StatusCode::OK);
    let cookie = cookie.expect("a session cookie");
    let (s, _, v) = remote_call(&f.app, "GET", "/api/station", Some(&cookie), None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["client"]["remote"], true);
    assert_eq!(v["client"]["read_only"], false);

    // folder actions and remote access itself stay on this PC
    let (s, _, _) = remote_call(&f.app, "POST", "/api/reveal", Some(&cookie), Some(json!({}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = remote_call(&f.app, "POST", "/api/remote/password", Some(&cookie), Some(json!({"password": "taken-over"}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);

    // a remote edit can't switch remote access off or move the recordings folder
    let mut st = v["station"].clone();
    st["settings"]["recordings_dir"] = json!("C:/elsewhere");
    st["frequencies"][0]["squelch"] = json!(7);
    let (s, _, v) = remote_call(&f.app, "PUT", "/api/station", Some(&cookie), Some(st)).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["station"]["frequencies"][0]["squelch"], 7);
    assert_eq!(v["station"]["settings"]["recordings_dir"], "");

    // watch-and-listen only
    let (_, mut st) = call_json(&f.app, "GET", "/api/station", None).await;
    st["station"]["settings"]["remote_read_only"] = json!(true);
    call_json(&f.app, "PUT", "/api/station", Some(st["station"].clone())).await;
    let (s, _, _) = remote_call(&f.app, "GET", "/api/status", Some(&cookie), None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _, _) = remote_call(&f.app, "POST", "/api/recording", Some(&cookie), Some(json!({"enabled": false}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN);
    let (s, _, _) = remote_call(&f.app, "GET", "/api/view", Some(&cookie), None).await;
    assert_eq!(s, StatusCode::OK, "a read-only device follows the shared waterfall view");
    let (s, _, _) = remote_call(&f.app, "PUT", "/api/view", Some(&cookie), Some(json!({"lo": 0.5}))).await;
    assert_eq!(s, StatusCode::FORBIDDEN, "but can't change it");

    // a new password signs everyone out
    call_json(&f.app, "POST", "/api/remote/password", Some(json!({"password": "another-pw"}))).await;
    let (s, _, _) = remote_call(&f.app, "GET", "/api/status", Some(&cookie), None).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn waterfall_view_is_kept_for_every_device() {
    let f = fixture();
    let (s, v) = call_json(&f.app, "GET", "/api/view", None).await;
    assert_eq!((s, v), (StatusCode::OK, json!({})), "nothing saved yet");
    let view = json!({"lo": 0.25, "hi": 0.5, "auto": false, "floor": -98, "ceil": -60, "scheme": "fire"});
    let (s, _) = call_json(&f.app, "PUT", "/api/view", Some(view.clone())).await;
    assert_eq!(s, StatusCode::OK);
    let (_, v) = call_json(&f.app, "GET", "/api/view", None).await;
    assert_eq!(v, view);
    let (s, _) = call_json(&f.app, "PUT", "/api/view", Some(json!([1, 2]))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "only an object");
    let (s, _) = call_json(&f.app, "PUT", "/api/view", Some(json!({"x": "a".repeat(5000)}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "only a small one");
    let (_, v) = call_json(&f.app, "GET", "/api/view", None).await;
    assert_eq!(v, view, "a refused view changes nothing");
}

#[tokio::test]
async fn spectrum_sends_times_open_channels_and_pages_back() {
    use base64::Engine;
    use crate::spectrum::{ChannelLevel, Line};
    let f = fixture();
    let ch = |open| ChannelLevel { freq_hz: 145_400_000, noise_db: -90.0, threshold_db: -80.0, signal_db: -60.0, open };
    for i in 0..5 {
        f.app.spectrum.push(Line { centre_hz: 145_300_000, sample_rate: 2_400_000, db: vec![-90.25, -12.0 - i as f32], channels: vec![ch(i == 4)], at_unix: 1000.0 + i as f64 });
    }
    let (s, v) = call_json(&f.app, "GET", "/api/spectrum?limit=2", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!((v["start"].as_u64(), v["first"].as_u64(), v["next"].as_u64(), v["count"].as_u64()), (Some(3), Some(0), Some(5), Some(2)));
    assert_eq!(v["times"], json!([1003.0, 1004.0]));
    assert_eq!(v["open"], json!([[], [145_400_000]]));
    let raw = base64::engine::general_purpose::STANDARD.decode(v["data"].as_str().unwrap()).unwrap();
    let tenths: Vec<i16> = raw.chunks(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    assert_eq!(tenths, [-903, -150, -903, -160], "tenths of a dB, rounded");

    let (_, older) = call_json(&f.app, "GET", "/api/spectrum?before=3&limit=10", None).await;
    assert_eq!((older["start"].as_u64(), older["count"].as_u64()), (Some(0), Some(3)));
    assert_eq!(older["times"], json!([1000.0, 1001.0, 1002.0]));
}

#[tokio::test]
async fn search_finds_transcribed_overs() {
    let f = fixture();
    let clip = f.dir.path().join("rec/145.400/2026/11/12/145.400_20261112_070201.mp3");
    std::fs::create_dir_all(clip.parent().unwrap()).unwrap();
    std::fs::write(&clip, b"ID3").unwrap();
    let t = crate::transcribe::Transcript {
        model: "m".into(),
        language: "hi".into(),
        overs: vec![crate::transcribe::OverText { offset_sec: 4.0, duration_sec: 2.0, text: "नमस्ते, VU22PR यहाँ".into(), language: Some("hi".into()) }],
        ..Default::default()
    };
    crate::transcribe::write(&clip, &t).unwrap();

    let (s, v) = call_json(&f.app, "GET", "/api/search?q=vu22pr%20%E0%A4%A8%E0%A4%AE%E0%A4%B8%E0%A5%8D%E0%A4%A4%E0%A5%87", None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!((v["total"].as_u64(), v["searched"].as_u64()), (Some(1), Some(1)));
    assert_eq!(v["hits"][0]["path"], "145.400/2026/11/12/145.400_20261112_070201.mp3");
    assert_eq!(v["hits"][0]["offset_sec"], 4.0);
    assert_eq!(v["hits"][0]["language"], "hi");
    assert_eq!(call_json(&f.app, "GET", "/api/search?q=vu3", None).await.1["total"], 0);
    assert_eq!(call(&f.app, "GET", &format!("/api/search?q={}", "a".repeat(201)), None).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn activity_counts_overs_per_frequency() {
    let f = fixture();
    assert_eq!(call_json(&f.app, "PUT", "/api/station", Some(two_repeaters())).await.0, StatusCode::OK);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
    let clip = f.dir.path().join("rec/145.400/2026/11/12/145.400_20261112_070201.mp3");
    std::fs::create_dir_all(clip.parent().unwrap()).unwrap();
    std::fs::write(&clip, b"ID3").unwrap();
    let t = now - 60.0;
    std::fs::write(clip.with_file_name("145.400_20261112_070201.segments.tsv"), format!("start_sec\tend_sec\tstart_unix\tstart_utc\tfrequency_hz\n0\t2\t{t}\tx\t145400000\n5\t7\t{}\tx\t145400000\n", t + 5.0)).unwrap();

    let (s, v) = call_json(&f.app, "GET", "/api/activity?utc_offset_min=330", None).await;
    assert_eq!(s, StatusCode::OK);
    let freqs = v["frequencies"].as_array().unwrap();
    assert_eq!(freqs.len(), 2, "both station frequencies, even the quiet one");
    let a = freqs.iter().find(|x| x["freq"] == "145.400").unwrap();
    assert_eq!((a["today"].as_u64(), a["week"].as_u64()), (Some(2), Some(2)));
    assert_eq!(a["daily"].as_array().unwrap().len(), 14);
    // serde_json's default float parsing can be off in the last bit, so compare to the millisecond
    let heard = a["last_heard_unix"].as_f64().unwrap();
    assert!((heard - (t + 5.0)).abs() < 1e-3, "{heard} vs {}", t + 5.0);
    assert_eq!(call(&f.app, "GET", "/api/activity?utc_offset_min=9999", None).await.0, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn retention_preview_endpoint() {
    let f = fixture();
    let clip = f.dir.path().join("rec/145.400/2026/11/12/a.mp3");
    std::fs::create_dir_all(clip.parent().unwrap()).unwrap();
    std::fs::write(&clip, "1234").unwrap();
    // Nothing is older than 30 days yet.
    let (s, v) = call_json(&f.app, "GET", "/api/retention-preview?days=30", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v, json!({"days": 30, "recordings": 0, "bytes": 0}));
    let (s, _) = call_json(&f.app, "GET", "/api/retention-preview?days=99999", None).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn status_reports_disk_space_and_whether_it_is_low() {
    let f = fixture();
    let (_, v) = call_json(&f.app, "GET", "/api/status", None).await;
    assert!(v["disk"]["low"].is_boolean());
    assert!(v["disk"]["total_bytes"].is_number());
}

#[tokio::test]
async fn transcripts_are_listed_and_deleted_with_their_recording() {
    let f = fixture();
    let clip = f.dir.path().join("rec/145.400/2026/12/21/145.400_20261221_070201.mp3");
    std::fs::create_dir_all(clip.parent().unwrap()).unwrap();
    std::fs::write(&clip, b"ID3").unwrap();
    let t = clip.with_file_name("145.400_20261221_070201.transcript.json");
    std::fs::write(&t, r#"{"model":"ggml-tiny.bin","language":"en","overs":[{"offset_sec":0.0,"duration_sec":2.0,"text":"VU22PR testing"}]}"#).unwrap();

    let (_, v) = call_json(&f.app, "GET", "/api/recordings", None).await;
    assert_eq!(v["recordings"][0]["transcript"]["overs"][0]["text"], "VU22PR testing");

    let path = "145.400/2026/12/21/145.400_20261221_070201.mp3";
    assert_eq!(call(&f.app, "DELETE", &format!("/api/recordings/{path}"), None).await.0, StatusCode::OK);
    assert!(!t.exists());
}

#[tokio::test]
async fn recordings_say_what_is_being_transcribed() {
    let f = fixture();
    let (_, st) = call_json(&f.app, "GET", "/api/station", None).await;
    let mut station = st["station"].clone();
    station["frequencies"] = json!([{"mhz": 145.4, "transcribe": true}, {"mhz": 145.2}]);
    station["settings"]["transcription"] = json!(true);
    station["settings"]["transcribe_model"] = json!("ggml-test.bin");
    std::fs::create_dir_all(f.dir.path().join("data/models")).unwrap();
    std::fs::write(f.dir.path().join("data/models/ggml-test.bin"), "x").unwrap();
    assert_eq!(call_json(&f.app, "PUT", "/api/station", Some(station)).await.0, StatusCode::OK);
    let now = chrono::Local::now();
    let clip = |freq: &str, min: i64| {
        let t = now - chrono::Duration::minutes(min);
        let path = format!("{freq}/{}/{freq}_{}.mp3", t.format("%Y/%m/%d"), t.format("%Y%m%d_%H%M%S"));
        let full = f.dir.path().join("rec").join(&path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, b"ID3").unwrap();
        path
    };
    let (new, old, other) = (clip("145.400", 1), clip("145.400", 5), clip("145.200", 3));
    let states = || async {
        let (_, v) = call_json(&f.app, "GET", "/api/recordings", None).await;
        [&new, &old, &other].map(|p| v["recordings"].as_array().unwrap().iter().find(|r| r["path"] == json!(p)).unwrap()["transcribing"].clone())
    };

    let set = |state: &str, current: Option<&String>| *f.app.transcription.lock().unwrap() = crate::transcribe::Status { state: state.into(), current: current.cloned(), ..Default::default() };
    set("no_model", None);
    assert_eq!(states().await, [json!(null), json!(null), json!(null)]);
    set("working", Some(&new));
    assert_eq!(states().await, [json!("working"), json!("waiting"), json!(null)]);
}

#[tokio::test]
async fn transcription_settings_and_status() {
    let f = fixture();
    let (s, v) = call_json(&f.app, "GET", "/api/transcription", None).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(v["models"], json!([]));
    assert_eq!(v["languages"], json!(["auto", "en", "gu", "hi"]));
    assert!(v["cpu_supported"].is_boolean());

    let (_, st) = call_json(&f.app, "GET", "/api/station", None).await;
    let mut station = st["station"].clone();
    assert_eq!((station["settings"]["transcription"].as_bool(), station["settings"]["transcribe_nets"].as_bool()), (Some(false), Some(true)));
    station["settings"]["transcribe_language"] = json!("fr");
    station["settings"]["transcribe_model"] = json!("..\\secret.bin");
    let (s, v) = call_json(&f.app, "PUT", "/api/station", Some(station.clone())).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    let msg = v.to_string();
    assert!(msg.contains("not one the app offers") && msg.contains("models folder"), "{msg}");
    station["frequencies"] = json!([{"mhz": 145.4, "language": "ta"}]);
    let (s, v) = call_json(&f.app, "PUT", "/api/station", Some(station.clone())).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);
    assert!(v.to_string().contains("145.400: transcription language"), "{v}");
    station["frequencies"] = json!([{"mhz": 145.4, "language": "gu"}]);
    station["settings"]["transcribe_language"] = json!("gu");
    station["settings"]["transcribe_model"] = json!("ggml-small.bin");
    assert_eq!(call_json(&f.app, "PUT", "/api/station", Some(station)).await.0, StatusCode::OK);
}

#[tokio::test]
async fn model_downloads_only_from_the_catalog_and_deletes_only_models() {
    let f = fixture();
    let (_, v) = call_json(&f.app, "GET", "/api/transcription", None).await;
    let catalog = v["catalog"].as_array().unwrap();
    assert!(catalog.iter().any(|m| m["recommended"] == true));
    assert!(catalog.iter().all(|m| m.get("sha256").is_none()), "checksums stay server-side");
    assert_eq!(v["download"], Value::Null);

    let (s, _) = call_json(&f.app, "POST", "/api/transcription/download", Some(json!({"file": "../../evil.bin"}))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    let models = f.dir.path().join("data/models");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("ggml-mine.bin"), "x").unwrap();
    std::fs::write(f.dir.path().join("data/station.json"), "{}").unwrap();
    assert_eq!(call(&f.app, "DELETE", "/api/transcription/models/station.json", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&f.app, "DELETE", "/api/transcription/models/..%2Fstation.json", None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(call(&f.app, "DELETE", "/api/transcription/models/ggml-mine.bin", None).await.0, StatusCode::OK);
    assert!(!models.join("ggml-mine.bin").exists());
    assert!(f.dir.path().join("data/station.json").exists());
    assert_eq!(call_json(&f.app, "POST", "/api/transcription/download/cancel", None).await.0, StatusCode::OK);
}

#[tokio::test]
async fn a_damaged_setup_is_kept_and_the_last_good_one_used() {
    let f = fixture();
    let (s, _) = call_json(&f.app, "PUT", "/api/station", Some(two_repeaters())).await;
    assert_eq!(s, StatusCode::OK);
    let data = f.app.paths.data_dir.clone();
    let bad = r#"{"frequencies": [{"mhz": 145.4, "modulation": "usb"}]}"#;
    std::fs::write(data.join("station.json"), bad).unwrap();

    let again = AppState::new(f.app.paths.clone());
    assert_eq!(again.station().frequencies.len(), 2);
    assert_eq!(again.station().nets.len(), 1);
    let (_, v) = call_json(&again, "GET", "/api/status", None).await;
    assert!(v["warnings"][0].as_str().unwrap().contains("last good copy"), "{v}");
    let damaged = std::fs::read_dir(&data).unwrap().flatten().find(|e| e.file_name().to_string_lossy().starts_with("station.damaged-")).expect("kept");
    assert_eq!(std::fs::read_to_string(damaged.path()).unwrap(), bad);

    let third = AppState::new(f.app.paths.clone());
    assert_eq!(third.station().frequencies.len(), 2, "station.json is whole again");
    assert!(third.setup_warning.is_none());
}

#[test]
fn a_damaged_setup_without_a_backup_is_still_kept() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(load_station(dir.path()), (Station::default(), None), "a new install has nothing to warn about");
    std::fs::write(dir.path().join("station.json"), "").unwrap();
    let (s, warning) = load_station(dir.path());
    assert_eq!(s, Station::default());
    assert!(warning.unwrap().contains("started empty"));
    assert!(std::fs::read_dir(dir.path()).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("station.damaged-")));
}

#[tokio::test]
async fn deleting_a_frequency_does_not_make_the_next_one_active() {
    let f = fixture();
    let notices = Arc::new(Mutex::new(Vec::<String>::new()));
    let n = notices.clone();
    *f.app.notifier.lock().unwrap() = Some(Arc::new(move |title: &str, _: &str| n.lock().unwrap().push(title.to_string())));
    let mut both = two_repeaters();
    both["nets"] = json!([]);
    both["frequencies"][0]["notify"] = json!(true);
    both["frequencies"][1]["notify"] = json!(true);
    let (s, v) = call_json(&f.app, "PUT", "/api/station", Some(both)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let now = chrono::NaiveDate::from_ymd_opt(2026, 12, 22).unwrap().and_hms_opt(12, 0, 0).unwrap();
    supervisor::tick(&f.app, now);
    f.app.live.get(LIVE_PORT_BASE).feed(&[0, 0, 0, 0]);
    supervisor::tick(&f.app, now);
    assert_eq!(*notices.lock().unwrap(), vec!["Repeater A (145.400 MHz) is active"]);

    let mut one = v["station"].clone();
    one["frequencies"].as_array_mut().unwrap().remove(0);
    let (s, _) = call_json(&f.app, "PUT", "/api/station", Some(one)).await;
    assert_eq!(s, StatusCode::OK);
    for restarted in [false, true] {
        if restarted {
            f.app.supervisor.lock().unwrap().retry_at = None;
        }
        supervisor::tick(&f.app, now);
        let (_, st) = call_json(&f.app, "GET", "/api/status", None).await;
        assert_eq!(st["frequencies"][0]["name"], "Repeater B");
        assert_eq!(st["frequencies"][0]["last_heard_unix"], Value::Null, "restarted: {restarted}");
    }
    assert_eq!(notices.lock().unwrap().len(), 1, "Repeater B never transmitted");

    f.app.live.get(LIVE_PORT_BASE).feed(&[0, 0, 0, 0]);
    supervisor::tick(&f.app, now);
    assert_eq!(notices.lock().unwrap().last().unwrap(), "Repeater B (145.200 MHz) is active", "real activity still notifies");
}

/// Stands in for the engine: runs until its stdin closes.
fn idle_engine(dir: &Path) -> String {
    let path = dir.join(if cfg!(windows) { "engine.cmd" } else { "engine.sh" });
    std::fs::write(&path, if cfg!(windows) { "@more >nul\r\n" } else { "#!/bin/sh\ncat >/dev/null\n" }).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path.to_string_lossy().into_owned()
}

#[tokio::test]
async fn a_stalled_dongle_restarts_the_engine() {
    let f = fixture();
    let app = AppState::new(Paths { engine_binary: idle_engine(f.dir.path()), ..f.app.paths.clone() });
    let (s, _) = call_json(&app, "PUT", "/api/station", Some(two_repeaters())).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(app.spectrum.ensure_listening(0), None);
    let now = chrono::NaiveDate::from_ymd_opt(2026, 12, 22).unwrap().and_hms_opt(12, 0, 0).unwrap();
    let line = || spectrum::Line { centre_hz: 145_300_000, sample_rate: 2_560_000, db: vec![-60.0], channels: vec![], at_unix: supervisor::now_unix() };
    let sup = || app.supervisor.lock().unwrap().clone();

    supervisor::tick(&app, now);
    assert!(app.process.status().running, "{:?}", sup().problem);
    for _ in 0..30 {
        app.spectrum.push(line());
        supervisor::tick(&app, now);
    }
    assert!(app.process.status().running && !sup().dongle_quiet(), "a steady signal is left alone");

    // a short gap is shown, and goes away by itself
    (0..5).for_each(|_| supervisor::tick(&app, now));
    let (_, st) = call_json(&app, "GET", "/api/status", None).await;
    assert_eq!(st["state"], "waiting");
    assert!(st["problem"].as_str().unwrap().contains("stopped sending"));
    app.spectrum.push(line());
    supervisor::tick(&app, now);
    assert!(app.process.status().running && sup().problem.is_none());

    // a long one restarts the engine
    let pid = app.process.status().pid;
    (0..10).for_each(|_| supervisor::tick(&app, now));
    assert!(!app.process.status().running);
    assert!(sup().problem.unwrap().contains("stopped sending"));
    supervisor::tick(&app, now);
    assert!(!app.process.status().running, "waits before trying again");
    app.supervisor.lock().unwrap().retry_at = None;
    supervisor::tick(&app, now);
    assert!(app.process.status().running && app.process.status().pid != pid);
    assert_eq!(sup().restarts, 1);
    app.process.stop(Duration::from_secs(5));
}

#[tokio::test]
async fn no_waterfall_port_is_not_a_stall() {
    let f = fixture();
    let app = AppState::new(Paths { engine_binary: idle_engine(f.dir.path()), ..f.app.paths.clone() });
    call_json(&app, "PUT", "/api/station", Some(two_repeaters())).await;
    let now = chrono::NaiveDate::from_ymd_opt(2026, 12, 22).unwrap().and_hms_opt(12, 0, 0).unwrap();
    (0..15).for_each(|_| supervisor::tick(&app, now));
    assert!(app.process.status().running);
    assert_eq!(app.supervisor.lock().unwrap().restarts, 0);
    app.process.stop(Duration::from_secs(5));
}

#[tokio::test]
async fn an_old_page_cannot_save_over_another_devices_change() {
    let f = fixture();
    let (_, first) = call_json(&f.app, "PUT", "/api/station", Some(two_repeaters())).await;
    let (_, got) = call_json(&f.app, "GET", "/api/station", None).await;
    assert_eq!(got["rev"], first["rev"]);
    let old = got["rev"].as_str().unwrap().to_string();

    // the phone adds a frequency
    let mut phone = got["station"].clone();
    phone["frequencies"].as_array_mut().unwrap().push(json!({"mhz": 145.5, "name": "New"}));
    let (s, saved) = call_json(&f.app, "PUT", &format!("/api/station?rev={old}"), Some(phone)).await;
    assert_eq!(s, StatusCode::OK);
    assert_ne!(saved["rev"], got["rev"]);
    let (_, st) = call_json(&f.app, "GET", "/api/status", None).await;
    assert_eq!(st["station_rev"], saved["rev"], "open pages can see that it changed");

    // the PC's page, which hasn't noticed, can't undo that
    let (s, refused) = call_json(&f.app, "PUT", &format!("/api/station?rev={old}"), Some(got["station"].clone())).await;
    assert_eq!(s, StatusCode::CONFLICT);
    assert_eq!(refused["rev"], saved["rev"]);
    assert_eq!(refused["station"]["frequencies"].as_array().unwrap().len(), 3);
    assert_eq!(f.app.station().frequencies.len(), 3);
}
