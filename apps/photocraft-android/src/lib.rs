//! Android entry point and platform services for PhotoCraft.
//!
//! Platform file operations integrate with Android's Storage Access Framework (SAF) through
//! [`craft::host::Files`], staging selected documents in app-private storage and committing saves
//! back through `ContentResolver`. Stylus telemetry (pressure, tilt, orientation, eraser end,
//! barrel button) is drained from `winit::platform::android` into `app.stylus.feed`.

#[cfg(target_os = "android")]
mod mobile_text_bar;
#[cfg(target_os = "android")]
mod system_fonts;

#[cfg(target_os = "android")]
mod android_app {
    use super::{mobile_text_bar, system_fonts};
    use android_activity::AndroidApp;
    use craft::host::{FileError, Files, PendingPick, PickId, PickKind, PickRequest, Picked, WriteIntent};
    use jni::{
        JavaVM, jni_sig, jni_str,
        objects::{JObject, JString, JValue},
    };
    use photocraft_doc::Document;
    use photocraft_engine::Session;
    use photocraft_format::RecoveryStore;
    use photocraft_ui_egui::{Inbox, PhotocraftApp, Recoverable, Services, theme::AppTheme};
    use std::cell::RefCell;
    use std::collections::{HashMap, VecDeque};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    const ANDROID_SHELL_MARKER: &str = "ARTCRAFT_PHOTOCRAFT_ANDROID_SHELL_V3_023";

    static ALIVE: AtomicBool = AtomicBool::new(true);

    struct AndroidFileBridge {
        app: AndroidApp,
        vm: Arc<JavaVM>,
    }

    impl AndroidFileBridge {
        fn new(app: AndroidApp) -> Result<Self, String> {
            // SAFETY: AndroidApp owns the live VM pointer for the lifetime of the activity.
            let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
            Ok(Self { app, vm: Arc::new(vm) })
        }

        fn clone_for_services(&self) -> Self {
            Self { app: self.app.clone(), vm: self.vm.clone() }
        }

        fn request_open(&self, id: u64, multiple: bool) -> Result<(), String> {
            self.vm
                .attach_current_thread(|env| -> jni::errors::Result<()> {
                    let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                    // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it.
                    let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                    env.call_method(
                        &*activity,
                        jni_str!("pcRequestOpen"),
                        jni_sig!("(JZ)V"),
                        &[JValue::Long(id as i64), JValue::Bool(multiple)],
                    )?;
                    Ok(())
                })
                .map_err(|e| e.to_string())
        }

        fn request_save(&self, id: u64, name: &str) -> Result<(), String> {
            self.vm
                .attach_current_thread(|env| -> jni::errors::Result<()> {
                    let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                    // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it.
                    let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                    let name = env.new_string(name)?;
                    let name_obj = JObject::from(name);
                    env.call_method(
                        &*activity,
                        jni_str!("pcRequestSave"),
                        jni_sig!("(JLjava/lang/String;)V"),
                        &[JValue::Long(id as i64), JValue::Object(&name_obj)],
                    )?;
                    Ok(())
                })
                .map_err(|e| e.to_string())
        }

        fn request_folder(&self, id: u64) -> Result<(), String> {
            self.vm
                .attach_current_thread(|env| -> jni::errors::Result<()> {
                    let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                    // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it.
                    let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                    env.call_method(
                        &*activity,
                        jni_str!("pcRequestFolder"),
                        jni_sig!("(J)V"),
                        &[JValue::Long(id as i64)],
                    )?;
                    Ok(())
                })
                .map_err(|e| e.to_string())
        }

        fn poll_result(&self) -> Result<Option<String>, String> {
            self.vm
                .attach_current_thread(|env| -> jni::errors::Result<Option<String>> {
                    let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                    // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it.
                    let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                    let value = env
                        .call_method(&*activity, jni_str!("pcPollPickerResult"), jni_sig!("()Ljava/lang/String;"), &[])?
                        .l()?;
                    if value.is_null() {
                        return Ok(None);
                    }
                    let value = JString::cast_local(env, value)?;
                    Ok(Some(value.try_to_string(env)?))
                })
                .map_err(|e| e.to_string())
        }

        fn intent_poll(&self) -> Result<Option<String>, String> {
            self.vm
                .attach_current_thread(|env| -> jni::errors::Result<Option<String>> {
                    let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                    // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it.
                    let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                    let value = match env.call_method(&*activity, jni_str!("intentPoll"), jni_sig!("()Ljava/lang/String;"), &[]) {
                        Ok(value) => value.l()?,
                        Err(error) => {
                            env.exception_clear();
                            return Err(error);
                        }
                    };
                    if value.is_null() {
                        return Ok(None);
                    }
                    let value = JString::cast_local(env, value)?;
                    Ok(Some(value.try_to_string(env)?))
                })
                .map_err(|e| e.to_string())
        }

        fn intent_pending(&self) -> Result<usize, String> {
            self.vm
                .attach_current_thread(|env| -> jni::errors::Result<usize> {
                    let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                    // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it.
                    let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                    let value = match env.call_method(&*activity, jni_str!("intentPending"), jni_sig!("()I"), &[]) {
                        Ok(value) => value.i()?,
                        Err(error) => {
                            env.exception_clear();
                            return Err(error);
                        }
                    };
                    Ok(value.max(0) as usize)
                })
                .map_err(|e| e.to_string())
        }

        fn files_dir(&self) -> Result<PathBuf, String> {
            self.vm
                .attach_current_thread(|env| -> jni::errors::Result<PathBuf> {
                    let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                    // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it.
                    let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                    let value = env.call_method(&*activity, jni_str!("pcFilesDir"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
                    let value = JString::cast_local(env, value)?;
                    let s: String = value.try_to_string(env)?;
                    Ok(PathBuf::from(s))
                })
                .map_err(|e| e.to_string())
        }

        fn commit_if_mapped(&self, path: &str) -> Result<String, String> {
            self.vm
                .attach_current_thread(|env| -> jni::errors::Result<String> {
                    let activity_raw = self.app.activity_as_ptr() as jni::sys::jobject;
                    // SAFETY: AndroidApp retains this global Activity reference; as_cast_raw borrows it.
                    let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
                    let path_j = env.new_string(path)?;
                    let path_obj = JObject::from(path_j);
                    let value = env
                        .call_method(
                            &*activity,
                            jni_str!("pcCommitIfMapped"),
                            jni_sig!("(Ljava/lang/String;)Ljava/lang/String;"),
                            &[JValue::Object(&path_obj)],
                        )?
                        .l()?;
                    let value = JString::cast_local(env, value)?;
                    Ok(value.try_to_string(env)?)
                })
                .map_err(|e| e.to_string())
        }
    }

    struct AndroidFiles {
        bridge: AndroidFileBridge,
        next_id: AtomicU64,
        open: Mutex<VecDeque<(PickId, PickRequest)>>,
        answered: Mutex<HashMap<PickId, Picked>>,
        pending_saves: Mutex<HashMap<PickId, Vec<u8>>>,
        last_folders: Mutex<HashMap<String, PathBuf>>,
    }

    impl AndroidFiles {
        fn new(bridge: AndroidFileBridge) -> Self {
            Self {
                bridge,
                next_id: AtomicU64::new(1),
                open: Mutex::new(VecDeque::new()),
                answered: Mutex::new(HashMap::new()),
                pending_saves: Mutex::new(HashMap::new()),
                last_folders: Mutex::new(HashMap::new()),
            }
        }

        fn suggested_name(request: &PickRequest) -> String {
            if let Some(name) = request.file_name.as_deref().filter(|s| !s.is_empty()) {
                let p = Path::new(name);
                if p.extension().is_none()
                    && let Some(ext) = request.suggested_extension.as_deref().filter(|e| !e.is_empty())
                {
                    return format!("{name}.{ext}");
                }
                return name.to_owned();
            }
            if let Some(ext) = request.suggested_extension.as_deref().filter(|e| !e.is_empty()) {
                return format!("Untitled.{ext}");
            }
            "Untitled.pcraft".to_string()
        }

        fn match_filter_index(request: &PickRequest, path: &Path) -> Option<usize> {
            let ext = path.extension()?.to_str()?.to_ascii_lowercase();
            request.filters.iter().position(|f| f.extensions.iter().any(|e| e == &ext))
        }

        fn record_folder(&self, purpose: &str, path: &Path) {
            if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                self.last_folders
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(purpose.to_owned(), parent.to_path_buf());
            }
        }

        fn poll(&self, ctx: &egui::Context) {
            for _ in 0..8 {
                let raw = match self.bridge.poll_result() {
                    Ok(Some(raw)) => raw,
                    Ok(None) => break,
                    Err(error) => {
                        log::error!("Android file picker polling failed: {error}");
                        break;
                    }
                };
                let value: serde_json::Value = match serde_json::from_str(&raw) {
                    Ok(value) => value,
                    Err(error) => {
                        log::error!("Invalid Android picker result: {error}: {raw}");
                        continue;
                    }
                };
                let Some(id_num) = value.get("id").and_then(serde_json::Value::as_u64) else {
                    log::error!("Android picker result has no request id: {raw}");
                    continue;
                };
                let id = PickId(id_num);
                let req = {
                    let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
                    let pos = open.iter().position(|(pid, _)| *pid == id);
                    pos.and_then(|idx| open.remove(idx)).map(|(_, req)| req)
                };
                let Some(request) = req else {
                    log::warn!("Ignoring stale Android picker reply {id_num}");
                    continue;
                };
                let status = value.get("status").and_then(serde_json::Value::as_str).unwrap_or("error");
                let kind = value.get("kind").and_then(serde_json::Value::as_str).unwrap_or("");
                let picked = match status {
                    "cancel" => {
                        self.pending_saves.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                        Picked::Cancelled
                    }
                    "ok" if kind == "open" => {
                        let paths: Vec<PathBuf> = value
                            .get("paths")
                            .and_then(serde_json::Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(serde_json::Value::as_str)
                            .map(PathBuf::from)
                            .collect();
                        if let Some(first) = paths.first() {
                            self.record_folder(&request.purpose, first);
                        }
                        if paths.is_empty() { Picked::Cancelled } else { Picked::Paths(paths) }
                    }
                    "ok" if kind == "save" => match value.get("path").and_then(serde_json::Value::as_str) {
                        Some(path_str) => {
                            let path = PathBuf::from(path_str);
                            self.record_folder(&request.purpose, &path);
                            if let Some(bytes) = self.pending_saves.lock().unwrap_or_else(|e| e.into_inner()).remove(&id) {
                                match self.write(&path, &bytes, WriteIntent::SaveAs) {
                                    Ok(_) => {
                                        let file_type = Self::match_filter_index(&request, &path);
                                        Picked::Saved { path, file_type }
                                    }
                                    Err(err) => Picked::Failed(err.to_string()),
                                }
                            } else {
                                let file_type = Self::match_filter_index(&request, &path);
                                Picked::Saved { path, file_type }
                            }
                        }
                        None => Picked::Failed("Android save returned no path".into()),
                    },
                    "ok" if kind == "folder" => match value.get("path").and_then(serde_json::Value::as_str) {
                        Some(path_str) => {
                            let path = PathBuf::from(path_str);
                            self.last_folders
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .insert(request.purpose.clone(), path.clone());
                            Picked::Paths(vec![path])
                        }
                        None => Picked::Cancelled,
                    },
                    _ => {
                        self.pending_saves.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                        Picked::Unavailable(
                            value
                                .get("message")
                                .and_then(serde_json::Value::as_str)
                                .unwrap_or("Android file operation failed")
                                .to_owned(),
                        )
                    }
                };
                self.answered.lock().unwrap_or_else(|e| e.into_inner()).insert(id, picked);
                ctx.request_repaint();
            }
            if !self.open.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            }
        }
    }

    impl Files for AndroidFiles {
        fn pick(&self, request: PickRequest) -> PickId {
            let id_num = self.next_id.fetch_add(1, Ordering::Relaxed);
            let id = PickId(id_num);
            let launch = match request.kind {
                PickKind::Open => self.bridge.request_open(id_num, false),
                PickKind::OpenMany => self.bridge.request_open(id_num, true),
                PickKind::Folder => self.bridge.request_folder(id_num),
                PickKind::Save => {
                    let suggested = Self::suggested_name(&request);
                    self.bridge.request_save(id_num, &suggested)
                }
            };
            if let Err(err) = launch {
                self.pending_saves.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                self.answered
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id, Picked::Unavailable(format!("Could not start Android file picker: {err}")));
            } else {
                self.open.lock().unwrap_or_else(|e| e.into_inner()).push_back((id, request));
            }
            id
        }

        fn take_answer(&self, id: PickId) -> Option<Picked> {
            self.answered.lock().unwrap_or_else(|e| e.into_inner()).remove(&id)
        }

        fn forget(&self, id: PickId) {
            self.open.lock().unwrap_or_else(|e| e.into_inner()).retain(|(pid, _)| *pid != id);
            self.answered.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
            self.pending_saves.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        }

        fn pending_pick(&self) -> Option<PendingPick> {
            self.open
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .front()
                .map(|(_, req)| PendingPick { request: req.clone(), sheet: false })
        }

        fn read(&self, path: &Path) -> Result<Vec<u8>, FileError> {
            fs::read(path).map_err(FileError::from)
        }

        fn write(&self, path: &Path, bytes: &[u8], _intent: WriteIntent) -> Result<bool, FileError> {
            write_mobile(&self.bridge, &path.to_string_lossy(), bytes).map_err(FileError::Other)?;
            Ok(false)
        }

        fn exists(&self, path: &Path) -> bool {
            path.exists()
        }

        fn last_folder(&self, purpose: &str) -> Option<PathBuf> {
            self.last_folders.lock().unwrap_or_else(|e| e.into_inner()).get(purpose).cloned()
        }

        fn save(&self, request: PickRequest, bytes: Vec<u8>) -> PickId {
            let id_num = self.next_id.fetch_add(1, Ordering::Relaxed);
            let id = PickId(id_num);
            let suggested = Self::suggested_name(&request);
            self.pending_saves.lock().unwrap_or_else(|e| e.into_inner()).insert(id, bytes);
            if let Err(err) = self.bridge.request_save(id_num, &suggested) {
                self.pending_saves.lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
                self.answered
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(id, Picked::Unavailable(format!("Could not start Android save picker: {err}")));
            } else {
                self.open.lock().unwrap_or_else(|e| e.into_inner()).push_back((id, request));
            }
            id
        }

        fn can_pick(&self) -> bool {
            true
        }

        fn browser_saves(&self) -> bool {
            false
        }
    }

    fn write_mobile(bridge: &AndroidFileBridge, path: &str, bytes: &[u8]) -> Result<(), String> {
        let target = Path::new(path);
        photocraft_format::atomic_write(target, bytes).map_err(|e| e.to_string())?;
        commit_saf_if_mapped(bridge, path)
    }

    fn write_encoded_mobile(
        bridge: &AndroidFileBridge,
        path: &str,
        encoded: &photocraft_io::Encoded,
        progress: &dyn Fn(f32),
    ) -> Result<(), String> {
        let target = Path::new(path);
        match encoded {
            photocraft_io::Encoded::Bytes(bytes) => photocraft_format::atomic_write_progress(target, bytes, progress),
            photocraft_io::Encoded::Psd(_) => {
                let len = encoded.encoded_len().unwrap_or(0);
                photocraft_format::atomic_write_stream_progress(target, len, progress, &mut |w| encoded.write_to(w))
            }
        }
        .map_err(|e| e.to_string())?;
        commit_saf_if_mapped(bridge, path)
    }

    fn commit_saf_if_mapped(bridge: &AndroidFileBridge, path: &str) -> Result<(), String> {
        match bridge.commit_if_mapped(path)? {
            state if state == "NONE" => Ok(()),
            state if state == "OK" => Ok(()),
            state if state.starts_with("ERROR:") => Err(state.trim_start_matches("ERROR:").trim().to_owned()),
            state => Err(format!("Unexpected Android save result: {state}")),
        }
    }

    type SharedRecovery = Rc<RefCell<Option<RecoveryStore>>>;

    fn with_store<R>(store: &SharedRecovery, f: impl FnOnce(&mut RecoveryStore) -> R) -> Result<R, String> {
        let mut slot = store.try_borrow_mut().map_err(|_| "crash recovery is busy".to_string())?;
        Ok(f(slot.as_mut().ok_or("no config directory")?))
    }

    fn same_file(a: &Path, b: &Path) -> bool {
        use std::os::unix::fs::MetadataExt;
        match (fs::metadata(a), fs::metadata(b)) {
            (Ok(ma), Ok(mb)) => ma.dev() == mb.dev() && ma.ino() == mb.ino(),
            _ => a == b,
        }
    }

    fn services(
        bridge: AndroidFileBridge,
        android_files: Arc<AndroidFiles>,
        config_dir: PathBuf,
        recovery_dir: PathBuf,
        inbox: Inbox,
    ) -> Services {
        let write_bridge = bridge.clone_for_services();
        let save_bridge = bridge.clone_for_services();
        let memo_load_path = config_dir.join("gpu-compositor.json");
        let memo_save_path = memo_load_path.clone();
        let presets_dir = config_dir.join("Presets");

        let recover_dir = recovery_dir.clone();
        let store: SharedRecovery = Rc::new(RefCell::new(Some(RecoveryStore::new(recovery_dir))));
        let (s1, s2, s4, s5) = (store.clone(), store.clone(), store.clone(), store.clone());

        let settings = craft::settings::SettingsStore::open_with(photocraft_engine::prefs::store_options(Some(&config_dir)));
        let preset_store = photocraft_engine::preset_store::open_dir_async(presets_dir);

        Services {
            inbox: Some(inbox),
            files: Some(android_files),
            settings: Some(settings),
            preset_store: Some(preset_store),
            import: Some(Box::new(|name: &str, bytes: &[u8], opts: &photocraft_io::ImportOptions| {
                photocraft_io::import_with_options(name, bytes, opts)
                    .map(|r| (r.document, r.warnings))
                    .map_err(|e| e.to_string())
            })),
            export: Some(Box::new(|doc: &Document, path: &str, settings: &photocraft_ui_egui::ExportSettings| {
                let opts = settings.io_options();
                photocraft_io::export(doc, path, &opts)
                    .map(|r| (r.bytes, r.warnings))
                    .map_err(|e| e.to_string())
            })),
            save_file: Some(Arc::new(
                move |doc: &Document,
                      path: &str,
                      settings: &photocraft_ui_egui::ExportSettings,
                      ctl: &photocraft_ui_egui::jobs_ui::SaveCtl| {
                    const ENCODE_SHARE: f32 = 0.85;
                    ctl.progress(0.0, "Encoding");
                    let opts = settings.io_options();
                    let cancelled = || ctl.check().is_err();
                    let progress = |f: f32| ctl.progress(f * ENCODE_SHARE, "");
                    let interrupt = photocraft_raster::Interrupt::new(&cancelled, &progress);
                    let r = photocraft_io::encode_with(doc, path, &opts, &interrupt).map_err(|e| e.to_string())?;
                    ctl.commit()?;
                    ctl.progress(ENCODE_SHARE, "Writing");
                    write_encoded_mobile(&save_bridge, path, &r.encoded, &|f| {
                        ctl.progress(ENCODE_SHARE + (0.99 - ENCODE_SHARE) * f, "")
                    })?;
                    ctl.progress(1.0, "");
                    Ok(r.warnings)
                },
            )),
            write: Some(Box::new(move |path: &str, bytes: &[u8]| write_mobile(&write_bridge, path, bytes))),
            file_stamp: Some(Box::new(|path: &str| {
                let meta = fs::metadata(path).ok()?;
                Some(photocraft_ui_egui::FileStamp { len: meta.len(), modified: meta.modified().ok() })
            })),
            same_file: Some(Box::new(|a: &str, b: &str| same_file(Path::new(a), Path::new(b)))),
            open_url: Some(Box::new(|url: &str| {
                if egui_winit::open_url::open_url(url) {
                    Ok(())
                } else {
                    Err("Failed to open URL".to_owned())
                }
            })),
            load_gpu_memo: Some(Box::new(move || fs::read_to_string(&memo_load_path).ok())),
            save_gpu_memo: Some(Box::new(move |text: &str| {
                photocraft_format::atomic_write(&memo_save_path, text.as_bytes()).map_err(|e| e.to_string())
            })),
            pen_end: Some(Box::new(winit::platform::android::stylus_pen_end)),
            right_button_down: Some(Box::new(winit::platform::android::stylus_barrel_down)),
            autosave: Some(Box::new(move |doc: &Arc<Document>, revision: u64, path: Option<&str>| {
                with_store(&s1, |s| s.autosave_checked(doc, revision, path.map(str::to_string)))?
            })),
            autosave_results: Some(Box::new(move || with_store(&s4, RecoveryStore::take_completed).unwrap_or_default())),
            flush_autosaves: Some(Box::new(move || with_store(&s5, RecoveryStore::flush).unwrap_or_default())),
            discard_autosave: Some(Box::new(move |id: u64| {
                let _ = with_store(&s2, |s| s.discard(id));
            })),
            recover: Some(Box::new(move || {
                photocraft_format::list_recovery(&recover_dir)
                    .into_iter()
                    .map(|e| Recoverable {
                        key: e.info.key.clone(),
                        name: e.info.document_name.clone(),
                        path: e.info.original_path.clone(),
                        load: Box::new(move || photocraft_format::recover(&e).map_err(|e| e.to_string())),
                    })
                    .collect()
            })),
            adopt_autosave: Some(Box::new(move |id: u64, key: &str| {
                let _ = with_store(&store, |s| s.adopt(id, key));
            })),
            ..Services::default()
        }
    }

    fn apply_android_modifiers(state: &mut egui::Modifiers, raw: &mut egui::RawInput) {
        let before = *state;
        let mut kept: Vec<egui::Event> = Vec::with_capacity(raw.events.len());
        for mut event in raw.events.drain(..) {
            match &mut event {
                egui::Event::ModifiersChanged(m) => {
                    state.shift = m.shift;
                    state.ctrl = m.ctrl;
                    state.alt = m.alt;
                    state.mac_cmd = m.mac_cmd;
                    state.command = m.command || m.ctrl;
                    kept.push(event);
                }
                egui::Event::Key { key, physical_key, pressed, modifiers, .. } => {
                    let tracked = physical_key.unwrap_or(*key);
                    match tracked {
                        egui::Key::ShiftLeft | egui::Key::ShiftRight => state.shift = *pressed,
                        egui::Key::ControlLeft | egui::Key::ControlRight => state.ctrl = *pressed,
                        egui::Key::AltLeft | egui::Key::AltRight => state.alt = *pressed,
                        _ => {}
                    }
                    state.mac_cmd = false;
                    state.command = state.ctrl;
                    if matches!(*key, egui::Key::Backspace | egui::Key::Delete) {
                        *modifiers = egui::Modifiers::default();
                    } else {
                        modifiers.shift |= state.shift;
                        modifiers.ctrl |= state.ctrl;
                        modifiers.alt |= state.alt;
                        modifiers.command |= state.command;
                    }
                    kept.push(event);
                }
                egui::Event::PointerButton { modifiers, .. } | egui::Event::MouseWheel { modifiers, .. } => {
                    modifiers.shift |= state.shift;
                    modifiers.ctrl |= state.ctrl;
                    modifiers.alt |= state.alt;
                    modifiers.command |= state.command;
                    kept.push(event);
                }
                egui::Event::Text(_) if state.ctrl || state.command || state.mac_cmd => {}
                egui::Event::WindowFocused(false) => {
                    *state = egui::Modifiers::default();
                    kept.push(event);
                }
                _ => kept.push(event),
            }
        }
        raw.events = kept;
        if *state != before {
            raw.events.push(egui::Event::ModifiersChanged(*state));
        }
    }

    fn android_clipboard_get(app: &AndroidApp) -> String {
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
        let activity_raw = app.activity_as_ptr() as jni::sys::jobject;
        vm.attach_current_thread(|env| -> jni::errors::Result<String> {
            let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
            let service = JObject::from(env.new_string("clipboard")?);
            let manager = env
                .call_method(&*activity, jni_str!("getSystemService"), jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"), &[JValue::Object(&service)])?
                .l()?;
            if manager.is_null() {
                return Ok(String::new());
            }
            let clip = env.call_method(&manager, jni_str!("getPrimaryClip"), jni_sig!("()Landroid/content/ClipData;"), &[])?.l()?;
            if clip.is_null() {
                return Ok(String::new());
            }
            let count = env.call_method(&clip, jni_str!("getItemCount"), jni_sig!("()I"), &[])?.i()?;
            if count <= 0 {
                return Ok(String::new());
            }
            let item = env
                .call_method(&clip, jni_str!("getItemAt"), jni_sig!("(I)Landroid/content/ClipData$Item;"), &[JValue::Int(0)])?
                .l()?;
            if item.is_null() {
                return Ok(String::new());
            }
            let text = env.call_method(&item, jni_str!("getText"), jni_sig!("()Ljava/lang/CharSequence;"), &[])?.l()?;
            let text = if !text.is_null() {
                text
            } else {
                env.call_method(
                    &item,
                    jni_str!("coerceToText"),
                    jni_sig!("(Landroid/content/Context;)Ljava/lang/CharSequence;"),
                    &[JValue::Object(&*activity)],
                )?
                .l()?
            };
            if text.is_null() {
                return Ok(String::new());
            }
            let text = env.call_method(&text, jni_str!("toString"), jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
            if text.is_null() {
                return Ok(String::new());
            }
            Ok(JString::cast_local(env, text)?.try_to_string(env)?)
        })
        .unwrap_or_default()
    }

    fn android_clipboard_set(app: &AndroidApp, text: &str) {
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
        let activity_raw = app.activity_as_ptr() as jni::sys::jobject;
        let _ = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
            let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
            let service = JObject::from(env.new_string("clipboard")?);
            let manager = env
                .call_method(&*activity, jni_str!("getSystemService"), jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"), &[JValue::Object(&service)])?
                .l()?;
            if manager.is_null() {
                return Ok(());
            }
            let text_obj = JObject::from(env.new_string(text)?);
            let label = JObject::from(env.new_string("egui")?);
            let clip = env
                .call_static_method(
                    jni_str!("android/content/ClipData"),
                    jni_str!("newPlainText"),
                    jni_sig!("(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;"),
                    &[JValue::Object(&label), JValue::Object(&text_obj)],
                )?
                .l()?;
            if !clip.is_null() {
                env.call_method(&manager, jni_str!("setPrimaryClip"), jni_sig!("(Landroid/content/ClipData;)V"), &[JValue::Object(&clip)])?;
            }
            Ok(())
        });
    }

    fn device_is_compact(app: &AndroidApp) -> Option<bool> {
        let jvm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
        let activity_raw = app.activity_as_ptr() as jni::sys::jobject;
        jvm.attach_current_thread(|env| -> jni::errors::Result<bool> {
            let activity = unsafe { env.as_cast_raw::<JObject>(&activity_raw)? };
            env.call_method(&*activity, jni_str!("isHighDensityDevice"), jni_sig!("()Z"), &[])?.z()
        })
        .ok()
    }

    fn is_first_mobile_init(dir: &Path) -> bool {
        let marker = dir.join("android_mobile_init_v1");
        if marker.is_file() {
            return false;
        }
        let _ = fs::create_dir_all(dir);
        let _ = fs::write(&marker, b"1");
        true
    }

    fn watch_incoming(bridge: &AndroidFileBridge, ctx: &egui::Context) {
        static WATCHER: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        if WATCHER.set(()).is_err() {
            return;
        }
        let bridge = bridge.clone_for_services();
        let ctx = ctx.clone();
        std::thread::spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if !ALIVE.load(Ordering::Relaxed) {
                break;
            }
            match bridge.intent_pending() {
                Ok(pending) if pending > 0 => ctx.request_repaint(),
                Ok(_) => {}
                Err(error) => {
                    log::info!("Launcher does not report incoming files: {error}");
                    break;
                }
            }
        });
    }

    fn drain_incoming(bridge: &AndroidFileBridge, inbox: &Inbox, warmup: &mut i64) {
        if *warmup > 0 {
            *warmup -= 1;
            return;
        }
        if *warmup < 0 {
            return;
        }
        for _ in 0..16 {
            match bridge.intent_poll() {
                Ok(Some(path)) => match fs::read(&path) {
                    Ok(bytes) => {
                        let name = Path::new(&path)
                            .file_name()
                            .map(|name| name.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "imported-file".to_string());
                        inbox.lock().unwrap_or_else(|e| e.into_inner()).push((name, bytes));
                    }
                    Err(error) => log::error!("Could not read incoming file {path}: {error}"),
                },
                Ok(None) => break,
                Err(_) => {
                    *warmup = -1;
                    break;
                }
            }
        }
    }

    struct PhotoCraftAndroidApp {
        inner: Box<PhotocraftApp>,
        bridge: AndroidFileBridge,
        android_files: Arc<AndroidFiles>,
        modifiers: egui::Modifiers,
        intent_inbox: Inbox,
        intent_warmup: i64,
        staged_seen: Vec<String>,
        staged_sweep_at: Option<std::time::Instant>,
        persist_last: Option<std::time::Instant>,
    }

    impl PhotoCraftAndroidApp {
        fn staged_media_file(&self, path: &str) -> Option<PathBuf> {
            let files = self.bridge.files_dir().ok()?;
            let media = files.join("media");
            let file = PathBuf::from(path);
            (file.parent() == Some(media.as_path())).then_some(file)
        }

        fn staged_sweep_orphans(bridge: &AndroidFileBridge, recent: &[String], open: &[String]) {
            let Ok(files) = bridge.files_dir() else { return };
            let media = files.join("media");
            let Ok(entries) = fs::read_dir(&media) else { return };
            for entry in entries.flatten() {
                let path = entry.path();
                if recent.iter().any(|k| Path::new(k) == path.as_path()) || open.iter().any(|k| Path::new(k) == path.as_path()) {
                    continue;
                }
                let Ok(meta) = entry.metadata() else { continue };
                if !meta.is_file() {
                    continue;
                }
                let fresh = meta.modified().ok().and_then(|at| at.elapsed().ok()).is_some_and(|age| age < std::time::Duration::from_secs(60));
                if fresh {
                    continue;
                }
                let _ = fs::remove_file(&path);
            }
        }

        fn staged_prune_tick(&mut self) {
            let current: Vec<String> = self.inner.ui.recent_files.clone();
            let open: Vec<String> = self.inner.session.documents().iter().filter_map(|doc| doc.path.clone()).collect();
            for stale in self.staged_seen.iter().filter(|path| !current.contains(*path) && !open.contains(*path)) {
                if let Some(file) = self.staged_media_file(stale) {
                    let _ = fs::remove_file(&file);
                }
            }
            if self.staged_sweep_at.is_some_and(|at| std::time::Instant::now() >= at) {
                self.staged_sweep_at = None;
                Self::staged_sweep_orphans(&self.bridge, &current, &open);
            }
            self.staged_seen = current;
        }

        fn persist_tick(&mut self) {
            let now = std::time::Instant::now();
            if self.persist_last.is_some_and(|last| now.duration_since(last) < std::time::Duration::from_secs(2)) {
                return;
            }
            self.persist_last = Some(now);
            self.persist_now();
        }

        fn persist_now(&mut self) {
            if let Some(flush) = self.inner.services.flush_autosaves.as_mut() {
                let _ = flush();
            }
        }
    }

    impl Drop for PhotoCraftAndroidApp {
        fn drop(&mut self) {
            ALIVE.store(false, Ordering::Relaxed);
        }
    }

    impl eframe::App for PhotoCraftAndroidApp {
        fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
            self.android_files.poll(ctx);
            watch_incoming(&self.bridge, ctx);
            drain_incoming(&self.bridge, &self.intent_inbox, &mut self.intent_warmup);
            self.staged_prune_tick();
            self.persist_tick();
            self.inner.logic(ctx, frame);
            if self.inner.session.has_jobs() || !self.inner.jobs.opens.is_empty() {
                ctx.request_repaint_after(std::time::Duration::from_millis(16));
            }
        }

        fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
            system_fonts::install_system_fonts(ui.ctx());
            self.inner.ui(ui, frame);
            mobile_text_bar::show_text_bar(ui.ctx());
        }

        fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
            mobile_text_bar::process_raw_input(ctx, raw);
            apply_android_modifiers(&mut self.modifiers, raw);
            photocraft_ui_egui::topbar_modifiers::apply_to_raw_input(&self.modifiers, raw);
            photocraft_ui_egui::topbar_modifiers::set_hardware_keyboard_connected(android_activity::hardware_keyboard_connected());
            if raw.events.iter().any(|event| matches!(event, egui::Event::WindowFocused(false))) {
                self.persist_now();
            }
            self.inner.raw_input_hook(ctx, raw);
        }

        fn on_exit(&mut self) {
            self.persist_now();
            self.inner.on_exit();
        }
    }

    #[unsafe(no_mangle)]
    fn android_main(android_app: AndroidApp) {
        #[allow(unused_unsafe)]
        unsafe {
            std::env::set_var("RUST_BACKTRACE", "1");
            if let Some(path) = android_app.internal_data_path().or_else(|| android_app.external_data_path()) {
                let tmp = path.join("tmp");
                let _ = fs::create_dir_all(&tmp);
                std::env::set_var("TMPDIR", &tmp);
            }
        }
        android_logger::init_once(
            android_logger::Config::default()
                .with_max_level(log::LevelFilter::Info)
                .with_tag("com.artcraft.photocraft"),
        );
        log::info!("{ANDROID_SHELL_MARKER} ready");
        egui_winit::android_activity::set_activity(android_app.activity_as_ptr());
        egui_winit::android_activity::set_vm(android_app.vm_as_ptr());
        system_fonts::install_font_env(&android_app);
        photocraft_ui_egui::type_tool::warm_fonts();

        let bridge = match AndroidFileBridge::new(android_app.clone()) {
            Ok(bridge) => bridge,
            Err(error) => {
                log::error!("PhotoCraft Android startup failed: {error}");
                return;
            }
        };
        let files_dir = match bridge.files_dir() {
            Ok(path) => path,
            Err(error) => {
                log::error!("Could not locate PhotoCraft app-private storage: {error}");
                return;
            }
        };
        let config_dir = files_dir.join("PhotoCraft");
        let cache_dir = files_dir.join("cache");
        let recovery_dir = config_dir.join("Recovery");
        let _ = fs::create_dir_all(&config_dir);
        let _ = fs::create_dir_all(&cache_dir);
        let _ = fs::create_dir_all(&recovery_dir);
        unsafe {
            std::env::set_var("XDG_DATA_HOME", &files_dir);
            std::env::set_var("XDG_CONFIG_HOME", &files_dir.join("config"));
            std::env::set_var("XDG_CACHE_HOME", &cache_dir);
        }

        let android_files = Arc::new(AndroidFiles::new(bridge.clone_for_services()));
        let intent_inbox: Inbox = Arc::new(Mutex::new(Vec::new()));
        let mut options = eframe::NativeOptions {
            viewport: egui::ViewportBuilder::default().with_title("PhotoCraft").with_drag_and_drop(true),
            renderer: eframe::Renderer::Wgpu,
            persistence_path: Some(config_dir.join("ui.ron")),
            android_app: Some(android_app),
            ..Default::default()
        };
        options.wgpu_options.surface.desired_maximum_frame_latency = Some(2);
        photocraft_ui_egui::gpu_canvas::use_adapter_limits(&mut options.wgpu_options.wgpu_setup);
        if let eframe::egui_wgpu::WgpuSetup::CreateNew(create) = &mut options.wgpu_options.wgpu_setup {
            create.instance_descriptor.backends = eframe::wgpu::Backends::VULKAN | eframe::wgpu::Backends::GL;
            create.instance_descriptor.flags = eframe::wgpu::InstanceFlags::empty();
            create.power_preference = eframe::wgpu::PowerPreference::HighPerformance;
        }

        let app_bridge = bridge.clone_for_services();
        let app_files = android_files.clone();
        let app_inbox = intent_inbox.clone();
        let result = eframe::run_native(
            "PhotoCraft",
            options,
            Box::new(move |cc| {
                let initial_theme = if egui_winit::system_theme::system_theme() == Some(egui::Theme::Light) {
                    AppTheme::pro_light()
                } else {
                    AppTheme::pro()
                };
                PhotocraftApp::setup_context(&cc.egui_ctx, initial_theme);
                let session = Session::new();
                let services = services(
                    app_bridge.clone_for_services(),
                    app_files.clone(),
                    config_dir.clone(),
                    recovery_dir.clone(),
                    app_inbox.clone(),
                );
                let mut app = PhotocraftApp::with_context(cc.egui_ctx.clone(), session, services);
                app.background_jobs = true;

                // Connect Android stylus telemetry directly to the live runtime StylusFeed.
                let poll_feed = app.stylus.feed.clone();
                app.services.tablet_poll = Some(Box::new(move |_focused| {
                    for sample in winit::platform::android::drain_stylus_samples() {
                        match sample {
                            Some(ev) => {
                                let s = photocraft_tablet::android::sample_from_motion(ev.pressure, ev.tilt_rad, ev.orientation_rad, ev.eraser);
                                poll_feed.set(Some(photocraft_ui_egui::stylus::PenSample {
                                    pressure: s.pressure,
                                    tilt_x: s.tilt_x,
                                    tilt_y: s.tilt_y,
                                    rotation: s.rotation,
                                    eraser: s.eraser,
                                }));
                            }
                            None => poll_feed.set(None),
                        }
                    }
                }));

                // On first launch on Android, configure a touch-friendly density and compact
                // iconic dock on phones so the canvas fills most of the display.
                if is_first_mobile_init(&config_dir) {
                    let compact_screen = device_is_compact(&app_bridge.app).unwrap_or(true);
                    if compact_screen {
                        app.apply_mobile_workspace();
                    }
                    if !android_activity::hardware_keyboard_connected() {
                        let _ = app.run("prefs.set", serde_json::json!({"values": {"interface.density": "comfortable"}}));
                    }
                }

                if let Some(rs) = cc.wgpu_render_state.clone() {
                    let info = rs.adapter.get_info();
                    log::info!("wgpu adapter: {} ({:?})", info.name, info.backend);
                    app.perf.gpu_info.set_adapter(&info);
                    if info.device_type != eframe::wgpu::DeviceType::Cpu {
                        app.set_wgpu(rs);
                        app.start_compositor(&cc.egui_ctx);
                    } else {
                        app.watch_window_device(&rs.device);
                    }
                }

                let app_clip = app_bridge.app.clone();
                mobile_text_bar::set_clipboard_getter(move || android_clipboard_get(&app_clip));
                let app_clip_set = app_bridge.app.clone();
                mobile_text_bar::set_clipboard_setter(move |text| android_clipboard_set(&app_clip_set, text));

                Ok(Box::new(PhotoCraftAndroidApp {
                    inner: app,
                    bridge: app_bridge,
                    android_files: app_files,
                    modifiers: egui::Modifiers::default(),
                    intent_inbox: app_inbox,
                    intent_warmup: 2,
                    staged_seen: Vec::new(),
                    staged_sweep_at: Some(std::time::Instant::now() + std::time::Duration::from_secs(30)),
                    persist_last: None,
                }))
            }),
        );
        if let Err(error) = result {
            log::error!("PhotoCraft Android exited with an error: {error}");
        }
    }
}
