//! HTTP backend for Frequency Recorder. The UI in app/ui talks only to this
//! API; the app writes the engine config itself from the user's station
//! (station.rs) and a supervisor (supervisor.rs) keeps the engine running.

pub mod activity;
pub mod gujarati;
pub mod libconfig;
pub mod live;
pub mod models;
mod own_page;
pub mod process;
pub mod recordings;
pub mod remote;
pub mod search;
pub mod spectrum;
pub mod station;
pub mod supervisor;
pub mod transcribe;
mod system;

use axum::body::Body;
use axum::extract::{Path as UrlPath, Query, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Value};
use station::{Station, LIVE_PORT_BASE};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tower::ServiceExt as _;
use tower_http::services::{ServeDir, ServeFile};

pub const LIVE_PORT_MAX: u16 = LIVE_PORT_BASE + 999;
/// The engine's audio rate in an NFM build (WAVE_RATE).
pub const LIVE_SAMPLE_RATE: u32 = 16000;
/// The engine reports "starting" until it has run this long.
const STARTING_FOR: Duration = Duration::from_secs(4);

/// Where things live on disk. The desktop shell decides these per platform.
#[derive(Clone, Debug)]
pub struct Paths {
    pub ui_dir: PathBuf,
    /// station.json, state.json and the generated engine.conf.
    pub data_dir: PathBuf,
    pub default_recordings_dir: PathBuf,
    pub engine_binary: String,
    /// sherpa-onnx's program for the Gujarati model (gujarati.rs).
    pub speech_binary: String,
    /// The app's own executable, for "Start with Windows". None where that makes no sense (dev server).
    pub autostart_exe: Option<PathBuf>,
}

pub struct AppState {
    pub paths: Paths,
    pub process: process::ProcessManager,
    pub live: live::LiveAudioManager,
    pub spectrum: spectrum::SpectrumFeed,
    pub supervisor: Mutex<supervisor::SupervisorState>,
    pub index: recordings::Index,
    station: Mutex<Station>,
    /// Held while a new setup is checked and saved, so two devices can't save over each other.
    saving: tokio::sync::Mutex<()>,
    /// Set when station.json couldn't be read at start.
    setup_warning: Option<String>,
    recording_enabled: Mutex<bool>,
    /// Shows a desktop notification (title, body); set by the Windows shell.
    pub notifier: Mutex<Option<Notifier>>,
    pub remote: remote::RemoteAccess,
    pub transcription: transcribe::Shared,
    pub downloads: models::Downloads,
}

pub type Notifier = Arc<dyn Fn(&str, &str) + Send + Sync>;

type Shared = Arc<AppState>;

/// The last setup that loaded or saved without trouble.
const STATION_BACKUP: &str = "station.backup.json";

struct ApiError(StatusCode, Value);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(self.1)).into_response()
    }
}

fn bad_request(msg: impl Into<String>) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, json!({"error": msg.into()}))
}

fn not_found() -> ApiError {
    ApiError(StatusCode::NOT_FOUND, json!({"error": "Not found"}))
}

fn internal(e: impl std::fmt::Display) -> ApiError {
    ApiError(StatusCode::INTERNAL_SERVER_ERROR, json!({"error": e.to_string()}))
}

type ApiResult = Result<Json<Value>, ApiError>;

fn read_json<T: serde::de::DeserializeOwned + Default>(path: &Path) -> T {
    std::fs::read_to_string(path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn write_json(path: &Path, value: &impl serde::Serialize) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(serde_json::to_string_pretty(value).unwrap().as_bytes())?;
        // on disk before it replaces the old file, so a power cut can't leave it empty
        f.sync_all()?;
    }
    std::fs::rename(tmp, path)
}

/// Loads station.json. One that can't be read is set aside, never overwritten,
/// and the last good copy is used instead. Also returns what to tell the user.
fn load_station(data_dir: &Path) -> (Station, Option<String>) {
    let path = data_dir.join("station.json");
    let backup = data_dir.join(STATION_BACKUP);
    let parse = |p: &Path| std::fs::read_to_string(p).map_err(|e| e.to_string()).and_then(|t| serde_json::from_str::<Station>(&t).map_err(|e| e.to_string()));
    if !path.exists() {
        return (Station::default(), None);
    }
    let error = match parse(&path) {
        Ok(s) => {
            let _ = write_json(&backup, &s);
            return (s, None);
        }
        Err(e) => e,
    };
    let aside = data_dir.join(format!("station.damaged-{}.json", supervisor::now_unix() as u64));
    let kept = match std::fs::rename(&path, &aside) {
        Ok(()) => format!("The damaged file is kept as {}.", aside.display()),
        Err(_) => format!("The damaged file is {}.", path.display()),
    };
    match parse(&backup) {
        Ok(s) => {
            let _ = write_json(&path, &s);
            (s, Some(format!("Your setup file was damaged ({error}), so the last good copy is in use. Check your frequencies and nets. {kept}")))
        }
        Err(_) => (Station::default(), Some(format!("Your setup file was damaged ({error}) and there is no good copy, so the app started empty. {kept}"))),
    }
}

#[derive(serde::Serialize, Deserialize)]
#[serde(default)]
struct Prefs {
    recording_enabled: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs { recording_enabled: true }
    }
}

impl AppState {
    pub fn new(paths: Paths) -> Shared {
        let (station, setup_warning) = load_station(&paths.data_dir);
        let prefs: Prefs = read_json(&paths.data_dir.join("state.json"));
        let remote = remote::RemoteAccess::load(&paths.data_dir);
        Arc::new(AppState {
            remote,
            paths,
            process: process::ProcessManager::new(),
            live: live::LiveAudioManager::default(),
            spectrum: Default::default(),
            supervisor: Mutex::new(Default::default()),
            index: Default::default(),
            station: Mutex::new(station),
            saving: Default::default(),
            setup_warning,
            recording_enabled: Mutex::new(prefs.recording_enabled),
            notifier: Mutex::new(None),
            transcription: Mutex::new(Default::default()),
            downloads: Default::default(),
        })
    }

    pub fn station(&self) -> Station {
        self.station.lock().unwrap().clone()
    }

    pub fn recording_enabled(&self) -> bool {
        *self.recording_enabled.lock().unwrap()
    }

    pub fn set_recording_enabled(&self, enabled: bool) -> std::io::Result<()> {
        *self.recording_enabled.lock().unwrap() = enabled;
        write_json(&self.paths.data_dir.join("state.json"), &Prefs { recording_enabled: enabled })
    }

    pub fn recordings_dir(&self) -> PathBuf {
        let s = self.station.lock().unwrap();
        if s.settings.recordings_dir.trim().is_empty() {
            self.paths.default_recordings_dir.clone()
        } else {
            PathBuf::from(s.settings.recordings_dir.trim())
        }
    }

    /// Makes sure the recordings folder exists, so it can be opened before anything is recorded.
    pub fn ensure_recordings_dir(&self) -> std::io::Result<PathBuf> {
        let dir = self.recordings_dir();
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    /// Starts the background supervisor. Call once, inside a tokio runtime.
    pub fn start_supervisor(self: &Arc<Self>) {
        let _ = self.ensure_recordings_dir();
        self.spectrum.ensure_listening(station::SPECTRUM_PORT);
        supervisor::spawn(self.clone());
        transcribe::spawn(self.clone());
    }
}

/// Resolves `relpath` under `base`, refusing anything that could escape it.
fn safe_subpath(base: &Path, relpath: &str) -> Result<PathBuf, ApiError> {
    let mut out = base.to_path_buf();
    for part in relpath.split(['/', '\\']) {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains(':') {
            return Err(ApiError(StatusCode::FORBIDDEN, json!({"error": "Path escapes the recordings folder"})));
        }
        out.push(part);
    }
    Ok(out)
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f).await.map_err(internal)
}

/// The local window has no Client extension: it is neither remote nor read-only.
fn client_of(c: Option<axum::Extension<remote::Client>>) -> remote::Client {
    c.map(|axum::Extension(c)| c).unwrap_or_default()
}

/// Tells one version of the setup from another, so a page can see that it's
/// showing an old one.
fn station_rev(s: &Station) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    serde_json::to_string(s).unwrap_or_default().hash(&mut h);
    format!("{:016x}", h.finish())
}

async fn get_station(State(app): State<Shared>, client: Option<axum::Extension<remote::Client>>) -> ApiResult {
    let station = app.station();
    Ok(Json(json!({
        "client": client_of(client),
        "rev": station_rev(&station),
        "station": station,
        "ctcss_tones": station::CTCSS_TONES.to_vec(),
        "default_recordings_dir": app.paths.default_recordings_dir,
        "autostart_available": app.paths.autostart_exe.is_some(),
    })))
}

fn fill_ids(s: &mut Station) {
    let stamp = supervisor::now_unix() as u64;
    for (i, f) in s.frequencies.iter_mut().enumerate().filter(|(_, f)| f.id.is_empty()) {
        f.id = format!("f{stamp}{i}");
    }
    for (i, n) in s.nets.iter_mut().enumerate().filter(|(_, n)| n.id.is_empty()) {
        n.id = format!("n{stamp}{i}");
    }
}

#[derive(Deserialize)]
struct BasedOn {
    /// The `rev` of the setup this one was made from.
    rev: Option<String>,
}

/// Saves the whole setup. With `?rev=` it's refused (409, with the current
/// setup) when another device saved in between, so nothing is lost: the page
/// puts its change into the current one and tries again.
async fn put_station(State(app): State<Shared>, client: Option<axum::Extension<remote::Client>>, Query(based_on): Query<BasedOn>, Json(mut new): Json<Station>) -> ApiResult {
    let _saving = app.saving.lock().await;
    let old = app.station();
    let old_rev = station_rev(&old);
    if based_on.rev.is_some_and(|r| r != old_rev) {
        return Err(ApiError(StatusCode::CONFLICT, json!({"error": "Your setup was changed on another device. Try again.", "station": old, "rev": old_rev})));
    }
    fill_ids(&mut new);
    let errors = new.validate();
    if !errors.is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, json!({"error": errors[0], "errors": errors})));
    }
    if client_of(client).remote {
        // other devices can't change who may reach the app, or where it saves on this PC
        new.settings.remote_access = old.settings.remote_access;
        new.settings.remote_read_only = old.settings.remote_read_only;
        new.settings.recordings_dir = old.settings.recordings_dir.clone();
        new.settings.autostart = old.settings.autostart;
    }
    if new.settings.autostart != old.settings.autostart {
        let exe = app.paths.autostart_exe.clone().ok_or_else(|| bad_request("Starting with Windows only works in the installed app."))?;
        let enabled = new.settings.autostart;
        blocking(move || system::set_autostart(&exe, enabled)).await?.map_err(bad_request)?;
    }
    write_json(&app.paths.data_dir.join("station.json"), &new).map_err(internal)?;
    let _ = write_json(&app.paths.data_dir.join(STATION_BACKUP), &new);
    *app.station.lock().unwrap() = new.clone();
    let _ = app.ensure_recordings_dir();
    remote::reconcile(&app).await;
    Ok(Json(json!({"rev": station_rev(&new), "station": new})))
}

async fn get_remote(State(app): State<Shared>) -> ApiResult {
    Ok(Json(remote::status(&app)))
}

#[derive(Deserialize)]
struct PasswordBody {
    password: String,
}

async fn post_remote_password(State(app): State<Shared>, Json(body): Json<PasswordBody>) -> ApiResult {
    let a = app.clone();
    blocking(move || a.remote.set_password(&a.paths.data_dir, &body.password)).await?.map_err(bad_request)?;
    remote::reconcile(&app).await;
    Ok(Json(remote::status(&app)))
}

#[derive(Deserialize)]
struct PlanBody {
    mhz: Vec<f64>,
}

async fn post_plan(Json(body): Json<PlanBody>) -> ApiResult {
    Ok(Json(json!({"plan": station::plan(&body.mhz)})))
}

async fn get_status(State(app): State<Shared>) -> ApiResult {
    let s = app.station();
    let sup = app.supervisor.lock().unwrap().clone();
    let enabled = app.recording_enabled();
    let running = app.process.status().running;
    let now = supervisor::now_unix();

    let state = if s.frequencies.is_empty() {
        "setup"
    } else if running && sup.dongle_quiet() {
        // not "armed": nothing can be recorded until the dongle delivers again
        "waiting"
    } else if running && sup.engine_started.is_some_and(|t| t.elapsed() >= STARTING_FOR) {
        // armed: auto-record is on and waits for squelch to open; what is
        // being written right now is each frequency's `recording`
        if enabled {
            "armed"
        } else {
            "listening"
        }
    } else if running {
        "starting"
    } else {
        "waiting"
    };

    let active_nets: Vec<&station::Net> = s.nets.iter().filter(|n| sup.active_nets.contains(&n.id)).collect();
    let frequencies: Vec<Value> = s
        .frequencies
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let port = LIVE_PORT_BASE + i as u16;
            let a = app.live.activity_of(&f.live_key());
            let net = active_nets.iter().find(|n| (n.mhz - f.mhz).abs() < 0.0005).map(|n| n.name.clone());
            let on_air = a.on_air && running;
            json!({"id": f.id, "mhz": f.mhz, "name": f.name, "port": port, "on_air": on_air, "recording": on_air && enabled && f.record, "level_dbfs": a.level_dbfs, "last_heard_unix": a.last_heard_unix, "net": net})
        })
        .collect();

    let mut warnings: Vec<String> = app.setup_warning.iter().cloned().collect();
    if running && enabled && app.process.logs(0).iter().any(|l| l.contains("Output disabled")) {
        warnings.push("A frequency has stopped being saved: the recorder couldn't write to the recordings folder. Check the folder in Settings, then switch to Listen only and back to Auto-record.".into());
    }
    let hours = s.settings.silence_warning_hours;
    if (state == "armed" || state == "listening") && hours > 0 {
        let reference = sup.last_heard_any.unwrap_or(0.0).max(sup.watching_since_unix.unwrap_or(now));
        if now - reference > hours as f64 * 3600.0 {
            warnings.push(format!("Nothing has been heard on any frequency for over {hours} hours. Check the antenna and the dongle."));
        }
    }
    let dir = app.recordings_dir();
    let free = system::free_space(&dir);
    let total = system::total_space(&dir);
    let disk_low = free.is_some_and(|f| system::disk_is_low(f, total));
    if let Some(f) = free.filter(|_| disk_low) {
        warnings.push(format!(
            "Only {} free on the recordings drive. Recording stops when it is full: delete old recordings, or choose a shorter time in Settings → Delete everyday recordings older than.",
            human_bytes(f)
        ));
    }
    let mhz: Vec<f64> = s.frequencies.iter().map(|f| f.mhz).collect();
    Ok(Json(json!({
        "recording_enabled": enabled,
        "station_rev": station_rev(&s),
        "state": state,
        "problem": sup.problem,
        "started_unix": if running { sup.engine_started_unix } else { None },
        "restarts": sup.restarts,
        "plan": station::plan(&mhz),
        "frequencies": frequencies,
        "active_nets": active_nets.iter().map(|n| &n.name).collect::<Vec<_>>(),
        "warnings": warnings,
        "recordings_dir": dir,
        "recordings_dir_exists": dir.is_dir(),
        "disk": {"used_bytes": sup.disk_used, "free_bytes": free, "total_bytes": total, "low": disk_low},
        "live_sample_rate": LIVE_SAMPLE_RATE,
    })))
}

fn human_bytes(b: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    if b as f64 >= GB {
        format!("{:.1} GB", b as f64 / GB)
    } else {
        format!("{} MB", b / (1024 * 1024))
    }
}

#[derive(Deserialize)]
struct RetentionQuery {
    days: u32,
}

async fn retention_preview(State(app): State<Shared>, Query(q): Query<RetentionQuery>) -> ApiResult {
    if q.days > 3650 {
        return Err(bad_request("days must be 0 to 3650"));
    }
    let base = app.recordings_dir();
    let p = blocking(move || recordings::retention_preview(&base, q.days, std::time::SystemTime::now())).await?;
    Ok(Json(json!({"days": q.days, "recordings": p.recordings, "bytes": p.bytes})))
}

#[derive(Deserialize)]
struct RecordingBody {
    enabled: bool,
}

async fn post_recording(State(app): State<Shared>, Json(body): Json<RecordingBody>) -> ApiResult {
    app.set_recording_enabled(body.enabled).map_err(internal)?;
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize)]
struct RecordingsQuery {
    /// Unix time range, inclusive start.
    from: Option<f64>,
    to: Option<f64>,
    limit: Option<usize>,
}

async fn list_recordings(State(app): State<Shared>, Query(q): Query<RecordingsQuery>) -> ApiResult {
    let base = app.recordings_dir();
    let b = base.clone();
    let a = app.clone();
    let mut recs = blocking(move || a.index.scan(&b)).await?;
    recs.retain(|r| q.from.map_or(true, |f| r.start_unix >= f) && q.to.map_or(true, |t| r.start_unix < t));
    if let Some(limit) = q.limit {
        recs.truncate(limit);
    }
    let b = base.clone();
    let station = app.station();
    let job = app.transcription.lock().unwrap().clone();
    let ready = transcribe::Ready::of(&app, &station);
    let recs = blocking(move || {
        // what the transcriber will get to; nothing while it's off or has no model
        let todo: std::collections::HashSet<String> = if matches!(job.state.as_str(), "loading" | "idle" | "working") {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
            transcribe::pending(&recs, &station, &b, now, ready).into_iter().map(|r| r.path.clone()).collect()
        } else {
            Default::default()
        };
        recs.into_iter()
            .map(|r| {
                let t = transcribe::read(&b.join(&r.path));
                let transcribing = match &t {
                    None if job.current.as_ref() == Some(&r.path) => Some("working"),
                    None if todo.contains(&r.path) => Some("waiting"),
                    _ => None,
                };
                let mut v = serde_json::to_value(r).unwrap();
                v["transcript"] = serde_json::to_value(t).unwrap();
                v["transcribing"] = json!(transcribing);
                v
            })
            .collect::<Vec<_>>()
    })
    .await?;
    Ok(Json(json!({"base_dir": base, "recordings": recs})))
}

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
}

async fn search_transcripts(State(app): State<Shared>, Query(q): Query<SearchQuery>) -> ApiResult {
    let query = q.q.unwrap_or_default();
    if query.chars().count() > 200 {
        return Err(bad_request("The search is too long."));
    }
    let base = app.recordings_dir();
    let results = blocking(move || search::search(&base, &app.index.scan(&base), &query)).await?;
    Ok(Json(serde_json::to_value(results).unwrap()))
}

#[derive(Deserialize)]
struct ActivityQuery {
    /// The viewer's offset from UTC in minutes (India: 330), so hours and days are theirs.
    utc_offset_min: Option<i64>,
    days: Option<u32>,
}

async fn get_activity(State(app): State<Shared>, Query(q): Query<ActivityQuery>) -> ApiResult {
    let offset = q.utc_offset_min.unwrap_or(0);
    let days = q.days.unwrap_or(14);
    if offset.abs() > 14 * 60 || days > 90 {
        return Err(bad_request("utc_offset_min must be within ±840 and days at most 90"));
    }
    let freqs: Vec<(String, String)> = app.station().frequencies.iter().map(|f| (station::fmt_mhz(f.mhz), f.name.clone())).collect();
    let base = app.recordings_dir();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let summary = blocking(move || activity::summarize(&app.index.scan(&base), &freqs, now, offset * 60, days)).await?;
    Ok(Json(json!({"utc_offset_min": offset, "frequencies": summary})))
}

async fn get_transcription(State(app): State<Shared>) -> ApiResult {
    let status = app.transcription.lock().unwrap().clone();
    let data = app.paths.data_dir.clone();
    Ok(Json(json!({
        "status": status,
        "models": transcribe::installed_models(&data),
        "models_dir": transcribe::models_dir(&data),
        "cpu_supported": transcribe::cpu_supported(),
        "languages": transcribe::LANGUAGES,
        "catalog": models::CATALOG,
        "download": app.downloads.status(),
    })))
}

#[derive(Deserialize)]
struct ModelBody {
    file: String,
}

async fn post_model_download(State(app): State<Shared>, Json(body): Json<ModelBody>) -> ApiResult {
    let model = models::find(&body.file).ok_or_else(|| bad_request("That isn't one of the models the app offers."))?;
    let dir = transcribe::models_dir(&app.paths.data_dir);
    app.downloads.start(&dir, model).map_err(|e| ApiError(StatusCode::CONFLICT, json!({"error": e})))?;
    Ok(Json(json!({"ok": true})))
}

async fn post_model_cancel(State(app): State<Shared>) -> ApiResult {
    app.downloads.cancel();
    Ok(Json(json!({"ok": true})))
}

async fn delete_model(State(app): State<Shared>, UrlPath(file): UrlPath<String>) -> ApiResult {
    if !transcribe::installed_models(&app.paths.data_dir).contains(&file) {
        return Err(not_found());
    }
    std::fs::remove_file(transcribe::models_dir(&app.paths.data_dir).join(&file)).map_err(internal)?;
    Ok(Json(json!({"ok": true})))
}

async fn delete_recording(State(app): State<Shared>, UrlPath(relpath): UrlPath<String>) -> ApiResult {
    let full = safe_subpath(&app.recordings_dir(), &relpath)?;
    if !full.is_file() || full.extension().and_then(|e| e.to_str()) != Some("mp3") {
        return Err(not_found());
    }
    std::fs::remove_file(&full).map_err(internal)?;
    for c in recordings::companions(&full) {
        let _ = std::fs::remove_file(c);
    }
    Ok(Json(json!({"ok": true})))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RevealBody {
    path: Option<String>,
}

async fn reveal(State(app): State<Shared>, body: Option<Json<RevealBody>>) -> ApiResult {
    let base = app.ensure_recordings_dir().map_err(internal)?;
    let target = match body.and_then(|b| b.0.path) {
        Some(rel) => {
            let full = safe_subpath(&base, &rel)?;
            if !full.exists() {
                return Err(not_found());
            }
            Some(full)
        }
        None => None,
    };
    system::reveal(&base, target.as_deref()).map_err(internal)?;
    Ok(Json(json!({"ok": true})))
}

async fn pick_folder(State(app): State<Shared>) -> ApiResult {
    let start = app.recordings_dir();
    let picked = blocking(move || system::pick_folder(&start)).await?.map_err(bad_request)?;
    Ok(Json(json!({"path": picked})))
}

#[derive(Deserialize)]
struct AudioQuery {
    download: Option<u8>,
}

async fn serve_audio(State(app): State<Shared>, UrlPath(relpath): UrlPath<String>, Query(q): Query<AudioQuery>, req: Request) -> Result<Response, ApiError> {
    let full = safe_subpath(&app.recordings_dir(), &relpath)?;
    if !full.is_file() {
        return Err(not_found());
    }
    let name = full.file_name().map(|n| n.to_string_lossy().replace('"', "")).unwrap_or_default();
    let mut resp = ServeFile::new(full).oneshot(req).await.map(|r| r.map(Body::new)).map_err(internal)?;
    if q.download == Some(1) {
        if let Ok(v) = axum::http::HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
            resp.headers_mut().insert(axum::http::header::CONTENT_DISPOSITION, v);
        }
    }
    Ok(resp)
}

#[derive(Deserialize)]
struct Since {
    #[serde(default)]
    since: u64,
}

async fn live_chunk(State(app): State<Shared>, UrlPath(port): UrlPath<u16>, Query(q): Query<Since>) -> ApiResult {
    if !(LIVE_PORT_BASE..=LIVE_PORT_MAX).contains(&port) {
        return Err(bad_request("Port out of range"));
    }
    let channel = app.live.get(port);
    if let Some(err) = &channel.error {
        return Err(bad_request(format!("Could not listen on port {port}: {err}")));
    }
    let (chunk, next) = channel.read_since(q.since);
    Ok(Json(json!({"chunk": base64::engine::general_purpose::STANDARD.encode(chunk), "next": next})))
}

#[derive(Deserialize)]
struct SpectrumQuery {
    #[serde(default)]
    since: u64,
    /// Older lines than this sequence number instead, for scrolling back.
    before: Option<u64>,
    limit: Option<usize>,
}

/// Waterfall lines as one base64 block of little-endian i16 tenths of a dB,
/// with each line's time and which channels' squelch was open.
/// How the waterfall is shown (zoom, levels, colours), shared by every device that opens the app.
/// The UI owns its fields; the backend only keeps it, as a small JSON object.
const VIEW_MAX_BYTES: usize = 4096;

async fn get_view(State(app): State<Shared>) -> ApiResult {
    let v: Value = read_json(&app.paths.data_dir.join("view.json"));
    Ok(Json(if v.is_object() { v } else { json!({}) }))
}

async fn put_view(State(app): State<Shared>, Json(v): Json<Value>) -> ApiResult {
    if !v.is_object() {
        return Err(bad_request("The view must be a JSON object."));
    }
    if v.to_string().len() > VIEW_MAX_BYTES {
        return Err(bad_request("The view is too large."));
    }
    write_json(&app.paths.data_dir.join("view.json"), &v).map_err(internal)?;
    Ok(Json(v))
}

async fn get_spectrum(State(app): State<Shared>, Query(q): Query<SpectrumQuery>) -> ApiResult {
    if let Some(err) = app.spectrum.ensure_listening(station::SPECTRUM_PORT) {
        return Err(bad_request(format!("Could not listen for the spectrum: {err}")));
    }
    let limit = q.limit.unwrap_or(900).clamp(1, 2000);
    let u = match q.before {
        Some(before) => app.spectrum.before(before, limit),
        None => app.spectrum.since(q.since, limit),
    };
    let last = u.lines.last();
    let bytes: Vec<u8> = u.lines.iter().flat_map(|l| l.db.iter().flat_map(|v| ((v * 10.0).round().clamp(-32768.0, 32767.0) as i16).to_le_bytes())).collect();
    let open: Vec<Vec<u32>> = u.lines.iter().map(|l| l.channels.iter().filter(|c| c.open).map(|c| c.freq_hz).collect()).collect();
    Ok(Json(json!({
        "start": u.start,
        "first": u.first,
        "next": u.next,
        "live": u.live,
        "count": u.lines.len(),
        "bins": last.map(|l| l.db.len()),
        "centre_hz": last.map(|l| l.centre_hz),
        "sample_rate": last.map(|l| l.sample_rate),
        "channels": last.map(|l| l.channels.clone()).unwrap_or_default(),
        "times": u.lines.iter().map(|l| l.at_unix).collect::<Vec<_>>(),
        "open": open,
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
    })))
}

async fn engine_log(State(app): State<Shared>, Query(q): Query<Since>) -> ApiResult {
    let since = q.since as usize;
    let lines = app.process.logs(since);
    let next = since + lines.len();
    let config = std::fs::read_to_string(app.paths.data_dir.join("engine.conf")).unwrap_or_default();
    Ok(Json(json!({"lines": lines, "next": next, "config": config, "binary": app.paths.engine_binary})))
}

pub fn router(app: Shared) -> Router {
    let index = app.paths.ui_dir.join("index.html");
    // the UI changes with app updates: always revalidate instead of running a cached copy
    let no_cache = tower_http::set_header::SetResponseHeaderLayer::overriding(axum::http::header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-cache"));
    let ui = Router::new().route_service("/", ServeFile::new(index)).nest_service("/static", ServeDir::new(app.paths.ui_dir.join("static"))).layer(no_cache);
    Router::new()
        .merge(ui)
        .route("/api/station", get(get_station).put(put_station))
        .route("/api/plan", post(post_plan))
        .route("/api/status", get(get_status))
        .route("/api/recording", post(post_recording))
        .route("/api/recordings", get(list_recordings))
        .route("/api/activity", get(get_activity))
        .route("/api/search", get(search_transcripts))
        .route("/api/transcription", get(get_transcription))
        .route("/api/transcription/download", post(post_model_download))
        .route("/api/transcription/download/cancel", post(post_model_cancel))
        .route("/api/transcription/models/:file", delete(delete_model))
        .route("/api/retention-preview", get(retention_preview))
        .route("/api/recordings/*relpath", delete(delete_recording))
        .route("/api/reveal", post(reveal))
        .route("/api/pick-folder", post(pick_folder))
        .route("/api/live/:port/chunk", get(live_chunk))
        .route("/api/engine/log", get(engine_log))
        .route("/api/spectrum", get(get_spectrum))
        .route("/api/view", get(get_view).put(put_view))
        .route("/api/remote", get(get_remote))
        .route("/api/remote/password", post(post_remote_password))
        .route("/audio/*relpath", get(serve_audio))
        .with_state(app)
}

/// The app as this PC sees it: no password, but only for its own page.
fn local_router(app: Shared) -> Router {
    router(app).layer(axum::middleware::from_fn(own_page::only))
}

/// Binds 127.0.0.1 on `port` (0 = any free port) and serves until the process exits.
/// Returns the port actually bound.
pub async fn serve(app: Shared, port: u16) -> std::io::Result<u16> {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", port)).await?;
    let bound = listener.local_addr()?.port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, local_router(app)).await;
    });
    Ok(bound)
}

#[cfg(test)]
mod tests;
