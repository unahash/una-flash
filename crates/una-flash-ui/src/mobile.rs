use crate::model::{Document, FileSlot, Form, Operation};
use android_activity::AndroidApp;
use anyhow::{bail, ensure, Context, Result};
use eframe::egui;
use jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
use jni::{JNIEnv, JavaVM};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use una_flash_core::{Action, Request};

pub(crate) enum Event {
    Document(FileSlot, Document),
    Text(i32, String),
    Status(String),
}

struct Inbox {
    ctx: egui::Context,
    events: Vec<Event>,
}
static INBOX: Mutex<Option<Inbox>> = Mutex::new(None);

pub fn register(ctx: egui::Context) {
    *INBOX.lock().unwrap_or_else(|e| e.into_inner()) = Some(Inbox {
        ctx,
        events: Vec::new(),
    });
}

pub fn events() -> Vec<Event> {
    INBOX
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .map(|inbox| std::mem::take(&mut inbox.events))
        .unwrap_or_default()
}

fn send(event: Event) {
    if let Some(inbox) = INBOX.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        inbox.events.push(event);
        inbox.ctx.request_repaint();
    }
}

#[no_mangle]
pub extern "system" fn Java_com_unahash_flash_MainActivity_documentChosen(
    mut env: JNIEnv,
    _class: JClass,
    slot: i32,
    uri: JString,
    name: JString,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(slot) = usize::try_from(slot)
            .ok()
            .and_then(|i| FileSlot::ALL.get(i))
            .copied()
        else {
            return;
        };
        if let (Ok(uri), Ok(name)) = (env.get_string(&uri), env.get_string(&name)) {
            send(Event::Document(
                slot,
                Document {
                    location: uri.into(),
                    label: name.into(),
                },
            ));
        }
    }));
}

#[no_mangle]
pub extern "system" fn Java_com_unahash_flash_MainActivity_textEntered(
    mut env: JNIEnv,
    _class: JClass,
    field: i32,
    text: JString,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if let Ok(value) = env.get_string(&text) {
            send(Event::Text(field, value.into()));
        }
    }));
}

#[no_mangle]
pub extern "system" fn Java_com_unahash_flash_MainActivity_notice(
    mut env: JNIEnv,
    _class: JClass,
    text: JString,
) {
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if let Ok(value) = env.get_string(&text) {
            send(Event::Status(value.into()));
        }
    }));
}

struct Bridge {
    vm: JavaVM,
    activity: GlobalRef,
}

#[derive(Clone)]
pub struct Mobile {
    bridge: Arc<Bridge>,
    app: AndroidApp,
    pub directory: PathBuf,
    cache: PathBuf,
}

impl Mobile {
    pub fn new(app: &AndroidApp) -> Result<Self> {
        // android-activity owns both JNI handles for this lifecycle. A global
        // reference keeps the Activity valid while an SSH worker finishes.
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }?;
        let (activity, directory, cache) = {
            let mut env = vm.attach_current_thread()?;
            let object = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
            let activity = env.new_global_ref(&object)?;
            let mut path = |method| -> Result<PathBuf> {
                let file = env
                    .call_method(&object, method, "()Ljava/io/File;", &[])?
                    .l()?;
                let js = JString::from(
                    env.call_method(&file, "getAbsolutePath", "()Ljava/lang/String;", &[])?
                        .l()?,
                );
                let path: String = env.get_string(&js)?.into();
                Ok(path.into())
            };
            (activity, path("getFilesDir")?, path("getCacheDir")?)
        };
        Ok(Self {
            bridge: Arc::new(Bridge { vm, activity }),
            app: app.clone(),
            directory,
            cache,
        })
    }

    pub fn content_rect(&self) -> android_activity::Rect {
        self.app.content_rect()
    }

    pub fn catalog_cache_dir(&self) -> PathBuf {
        self.cache.join("catalog-cache")
    }

    pub fn ssh_key_dir(&self) -> PathBuf {
        self.directory.join("ssh")
    }

    fn call<T>(&self, f: impl FnOnce(&mut JNIEnv, &JObject) -> Result<T>) -> Result<T> {
        let mut env = self.bridge.vm.attach_current_thread()?;
        // Limit JNI locals also when called from the long-lived render thread.
        env.with_local_frame(16, |env| {
            let result = f(env, self.bridge.activity.as_obj());
            if env.exception_check()? {
                let exception = env.exception_occurred()?;
                env.exception_clear()?;
                let message = JString::from(
                    env.call_method(&exception, "toString", "()Ljava/lang/String;", &[])?
                        .l()?,
                );
                let text: String = env.get_string(&message)?.into();
                bail!("{text}");
            }
            result
        })
    }

    pub fn load(&self) -> Form {
        let file = self.directory.join("connection.json");
        match fs::read(file) {
            Ok(data) => serde_json::from_slice(&data).unwrap_or_default(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.legacy_preferences().unwrap_or_default()
            }
            Err(_) => Form::default(),
        }
    }

    // 0.1.0 stored URI grants and connection fields in Android SharedPreferences.
    // Keep using the original grants until the operator changes the selection.
    fn legacy_preferences(&self) -> Result<Form> {
        self.call(|env, activity| {
            let name = env.new_string("selected")?;
            let prefs = env
                .call_method(
                    activity,
                    "getSharedPreferences",
                    "(Ljava/lang/String;I)Landroid/content/SharedPreferences;",
                    &[JValue::Object(&name), JValue::Int(0)],
                )?
                .l()?;
            let mut field = |key: &str, fallback: &str| -> Result<String> {
                env.with_local_frame(4, |env| {
                    let key = env.new_string(key)?;
                    let value = env
                        .call_method(
                            &prefs,
                            "getString",
                            "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;",
                            &[JValue::Object(&key), JValue::Object(&JObject::null())],
                        )?
                        .l()?;
                    if value.is_null() {
                        return Ok(fallback.to_owned());
                    }
                    let value = JString::from(value);
                    let text: String = env.get_string(&value)?.into();
                    Ok(text)
                })
            };
            let mut form = Form {
                host: field("host", "")?,
                port: field("port", "22")?,
                sha256: field("digest", "")?,
                ..Form::default()
            };
            for (slot, key) in [
                (FileSlot::Identity, "identity"),
                (FileSlot::HostKeys, "known_hosts"),
                (FileSlot::Firmware, "firmware"),
            ] {
                let location = field(key, "")?;
                let label = field(&format!("{key}-label"), &location)?;
                *form.file_mut(slot) = Document { location, label };
            }
            Ok(form)
        })
    }

    pub fn save(&self, form: &Form) -> Result<()> {
        let tmp = self.directory.join("connection.tmp");
        fs::write(&tmp, serde_json::to_vec(form)?)?;
        fs::rename(tmp, self.directory.join("connection.json"))?;
        Ok(())
    }

    pub fn pick(&self, slot: FileSlot) -> Result<()> {
        let index = FileSlot::ALL.iter().position(|v| *v == slot).unwrap() as i32;
        self.call(|env, obj| {
            env.call_method(obj, "pickFile", "(I)V", &[JValue::Int(index)])?;
            Ok(())
        })
    }

    pub fn edit(&self, field: i32, title: &str, value: &str) -> Result<()> {
        self.call(|env, obj| {
            let title = env.new_string(title)?;
            let value = env.new_string(value)?;
            env.call_method(
                obj,
                "editField",
                "(ILjava/lang/String;Ljava/lang/String;)V",
                &[
                    JValue::Int(field),
                    JValue::Object(&title),
                    JValue::Object(&value),
                ],
            )?;
            Ok(())
        })
    }

    pub fn busy(&self, on: bool) -> Result<()> {
        self.call(|env, obj| {
            env.call_method(obj, "keepAwake", "(Z)V", &[JValue::Bool(on.into())])?;
            Ok(())
        })
    }

    fn copy(&self, uri: &str, dest: &Path, limit: i64) -> Result<()> {
        ensure!(
            uri.starts_with("content://"),
            "Выберите документ в системном проводнике."
        );
        self.call(|env, obj| {
            let uri = env.new_string(uri)?;
            let path = env.new_string(dest.to_string_lossy())?;
            env.call_method(
                obj,
                "copyDocument",
                "(Ljava/lang/String;Ljava/lang/String;J)V",
                &[
                    JValue::Object(&uri),
                    JValue::Object(&path),
                    JValue::Long(limit),
                ],
            )?;
            Ok(())
        })
    }

    pub fn copy_axe_document(
        &self,
        location: &str,
    ) -> Result<(Option<tempfile::TempDir>, PathBuf)> {
        if location.starts_with("content://") {
            let imports = self.cache.join("una-flash-input");
            fs::create_dir_all(&imports)?;
            let tmp = tempfile::Builder::new()
                .prefix("axe-")
                .tempdir_in(&imports)?;
            let dst = tmp.path().join("una-axe-app.bin");
            self.copy(
                location,
                &dst,
                una_flash_core::esp32::MAX_ESP32_APP_BYTES as i64,
            )?;
            Ok((Some(tmp), dst))
        } else {
            let local = PathBuf::from(location);
            ensure!(
                local.is_file() && local.starts_with(&self.cache),
                "Select a firmware file in the system picker or download a release from the catalog."
            );
            Ok((None, local))
        }
    }

    fn prepare_ssh_files(
        &self,
        form: &Form,
        tmp: &Path,
    ) -> Result<(Option<PathBuf>, Option<PathBuf>)> {
        let path = |name| tmp.join(name);
        let identity_file = if !form.identity.location.trim().is_empty() {
            if form.identity.location.starts_with("content://") {
                let dst = path("key");
                self.copy(&form.identity.location, &dst, 1024 * 1024)?;
                Some(dst)
            } else {
                let local = PathBuf::from(form.identity.location.trim());
                let key_dir = self.ssh_key_dir();
                ensure!(
                    local.is_file() && key_dir.is_dir(),
                    "Select an SSH key in the system picker or generate one in UNA Flash."
                );
                let canon_local = fs::canonicalize(&local)?;
                let canon_dir = fs::canonicalize(&key_dir)?;
                ensure!(
                    canon_local.starts_with(&canon_dir),
                    "Select an SSH key in the system picker or generate one in UNA Flash."
                );
                Some(canon_local)
            }
        } else {
            None
        };
        let known_hosts = if !form.known_hosts.location.trim().is_empty() {
            let dst = path("pins");
            self.copy(&form.known_hosts.location, &dst, 4 * 1024 * 1024)?;
            Some(dst)
        } else {
            None
        };
        Ok((identity_file, known_hosts))
    }

    pub fn reboot(&self, form: Form) -> Result<serde_json::Value> {
        let imports = self.cache.join("una-flash-input");
        fs::create_dir_all(&imports)?;
        let tmp = tempfile::Builder::new()
            .prefix("reboot-")
            .tempdir_in(&imports)?;
        let (identity_file, known_hosts) = self.prepare_ssh_files(&form, tmp.path())?;
        una_flash_core::reboot_controller(&Request {
            action: Action::Status,
            host: form.host.trim().into(),
            port: form.port.trim().parse()?,
            username: form.username.trim().into(),
            password: (!form.password.is_empty()).then(|| form.password.as_str().to_owned()),
            firmware: PathBuf::new(),
            known_hosts,
            identity_file,
            sha256: String::new(),
            confirm: None,
            backup_dir: PathBuf::new(),
            passphrase: (!form.passphrase.is_empty()).then(|| form.passphrase.as_str().to_owned()),
            allow_unsigned_local: false,
        })
    }

    pub fn run(
        &self,
        op: Operation,
        form: Form,
        token: Option<String>,
        mut progress: impl FnMut(&str),
    ) -> Result<serde_json::Value> {
        progress("Чтение выбранных документов…");
        let imports = self.cache.join("una-flash-input");
        fs::create_dir_all(&imports)?;
        let tmp = tempfile::Builder::new()
            .prefix("job-")
            .tempdir_in(&imports)?;
        let path = |name| tmp.path().join(name);
        let (identity_file, known_hosts) = self.prepare_ssh_files(&form, tmp.path())?;
        let firmware_path = if form.firmware.location.starts_with("content://") {
            let dst = path("firmware.zip");
            self.copy(&form.firmware.location, &dst, 96 * 1024 * 1024)?;
            dst
        } else {
            let local = PathBuf::from(&form.firmware.location);
            ensure!(
                local.is_file() && local.starts_with(&self.cache),
                "Выберите документ в системном проводнике или скачайте выпуск из каталога."
            );
            local
        };
        una_flash_core::execute(
            &Request {
                action: match op {
                    Operation::Check => Action::Check,
                    Operation::Install => Action::Install,
                    Operation::Status => Action::Status,
                },
                host: form.host.trim().into(),
                port: form.port.trim().parse()?,
                username: form.username.trim().into(),
                password: (!form.password.is_empty()).then(|| form.password.as_str().to_owned()),
                firmware: firmware_path,
                known_hosts,
                identity_file,
                sha256: form.sha256.trim().into(),
                confirm: token,
                backup_dir: self.directory.join("backups"),
                passphrase: (!form.passphrase.is_empty())
                    .then(|| form.passphrase.as_str().to_owned()),
                allow_unsigned_local: form.allow_unsigned_local,
            },
            progress,
        )
    }

    pub fn backups(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.directory.join("backups")) else {
            return vec![];
        };
        let mut files: Vec<_> = entries
            .flatten()
            .filter(|e| {
                e.file_type().is_ok_and(|t| t.is_dir()) && e.path().join("manifest.json").is_file()
            })
            .map(|e| {
                (
                    e.metadata().ok().and_then(|m| m.modified().ok()),
                    e.file_name().to_string_lossy().into_owned(),
                )
            })
            .collect();
        files.sort_by(|a, b| b.cmp(a));
        files.into_iter().map(|(_, n)| n).collect()
    }

    pub fn export(&self, name: &str) -> Result<()> {
        use zip::write::SimpleFileOptions;
        ensure!(
            Path::new(name).components().count() == 1 && self.backups().iter().any(|n| n == name),
            "Неверная копия."
        );
        let source = self.directory.join("backups").join(name);
        let mut destination = tempfile::NamedTempFile::new_in(&self.cache)?;
        {
            let mut zip = zip::ZipWriter::new(destination.as_file_mut());
            for member in std::iter::once("manifest.json")
                .chain(una_flash_core::backup::FILES.iter().copied())
            {
                let file = source.join(member);
                if !file.exists() {
                    continue;
                }
                let metadata = fs::symlink_metadata(&file)?;
                ensure!(
                    metadata.is_file() && metadata.len() <= 1024 * 1024,
                    "Некорректный архив резервной копии."
                );
                zip.start_file(
                    member,
                    SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
                )?;
                std::io::copy(&mut fs::File::open(file)?, &mut zip)?;
            }
            zip.finish()?;
        }
        let name = format!("UNA-Backup-{name}.zip");
        // MainActivity removes this private temporary file when SAF finishes or cancels.
        let (_, path) = destination.keep().context("Не удалось подготовить ZIP.")?;
        let result = self.call(|env, obj| {
            let source = env.new_string(path.to_string_lossy())?;
            let name = env.new_string(name)?;
            env.call_method(
                obj,
                "exportFile",
                "(Ljava/lang/String;Ljava/lang/String;)V",
                &[JValue::Object(&source), JValue::Object(&name)],
            )?;
            Ok(())
        });
        if result.is_err() {
            let _ = fs::remove_file(path);
        }
        result
    }

    pub fn open_url(&self, url: &str) -> Result<()> {
        ensure!(
            url.starts_with("https://"),
            "Only HTTPS URLs can be opened externally."
        );
        self.call(|env, obj| {
            let target = env.new_string(url)?;
            env.call_method(
                obj,
                "openUrl",
                "(Ljava/lang/String;)V",
                &[JValue::Object(&target)],
            )?;
            Ok(())
        })
    }

    pub fn export_apk(&self, source: &Path, file_name: &str) -> Result<()> {
        ensure!(source.is_file(), "Downloaded APK file is missing.");
        ensure!(
            Path::new(file_name).components().count() == 1 && file_name.ends_with(".apk"),
            "Invalid APK file name."
        );
        let mut destination = tempfile::NamedTempFile::new_in(&self.cache)?;
        std::io::copy(&mut fs::File::open(source)?, destination.as_file_mut())?;
        let (_, path) = destination.keep().context("Failed to stage APK export.")?;
        let result = self.call(|env, obj| {
            let src = env.new_string(path.to_string_lossy())?;
            let name = env.new_string(file_name)?;
            env.call_method(
                obj,
                "exportApk",
                "(Ljava/lang/String;Ljava/lang/String;)V",
                &[JValue::Object(&src), JValue::Object(&name)],
            )?;
            Ok(())
        });
        if result.is_err() {
            let _ = fs::remove_file(path);
        }
        result
    }
}
