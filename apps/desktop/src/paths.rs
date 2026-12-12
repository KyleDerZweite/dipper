use anyhow::{Context, Result, ensure};
use std::{
    env,
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::PathBuf,
};

pub struct AppPaths {
    pub data: PathBuf,
    pub state: PathBuf,
    pub settings: PathBuf,
    pub worker: PathBuf,
    pub clipboard_helper: PathBuf,
}

impl AppPaths {
    pub fn lock_session(&self) -> Result<fs::File> {
        use fs2::FileExt;
        let runtime = PathBuf::from(
            env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is unavailable")?,
        );
        ensure!(runtime.is_absolute(), "runtime directory must be absolute");
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(runtime.join("feder-app.lock"))?;
        lock.try_lock_exclusive()
            .context("Feder is already running in this desktop session")?;
        let executable = env::current_exe()?;
        let bin = executable
            .parent()
            .context("application executable directory")?;
        if let Some(releases) = bin.parent()
            && releases.file_name().is_some_and(|name| name == "releases")
            && let Some(prefix) = releases.parent()
        {
            ensure!(
                !prefix.join("install-transaction.json").exists(),
                "Feder installation was interrupted. Run install.py --recover before launching."
            );
        }
        Ok(lock)
    }

    pub fn resolve() -> Result<Self> {
        let home = env::var_os("HOME").context("HOME is unavailable")?;
        let home = PathBuf::from(home);
        let data = app_storage_dir(&home, "DATA_DIR", "XDG_DATA_HOME", ".local/share");
        let state = app_storage_dir(&home, "STATE_DIR", "XDG_STATE_HOME", ".local/state");
        ensure!(
            data.is_absolute() && state.is_absolute(),
            "application storage paths must be absolute"
        );
        let executable = env::current_exe()?;
        let bin = executable
            .parent()
            .context("application executable directory")?;
        Ok(Self {
            settings: data.join("settings.json"),
            data,
            state,
            worker: bin.join("feder-worker"),
            clipboard_helper: bin.join("feder-clipboard"),
        })
    }

    pub fn ensure_desktop_identity(&self) -> Result<()> {
        let home = PathBuf::from(env::var_os("HOME").context("HOME is unavailable")?);
        let applications = env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local/share"))
            .join("applications");
        fs::create_dir_all(&applications)?;
        let path = applications.join("io.github.KyleDerZweite.feder.desktop");
        let executable = env::current_exe()?;
        let escaped = executable
            .to_string_lossy()
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('`', "\\`")
            .replace('$', "\\$");
        let data_home = applications
            .parent()
            .context("application data directory")?
            .to_path_buf();
        let brand_dir = data_home.join("feder/branding");
        let icon = brand_dir.join("logo.png");
        let escape_icon = |icon: &std::path::Path| {
            icon.to_string_lossy()
                .replace('\\', "\\\\")
                .replace('\n', "\\n")
                .replace('\r', "\\r")
        };
        let icon_name = escape_icon(&icon);
        // Pre-rename entries used the dipper desktop ID, Name=Dipper, and the
        // dipper/branding icon. Recognize those exact generated forms so they
        // can be upgraded; installed or user-edited entries stay untouched.
        let legacy_icon_name = escape_icon(&data_home.join("dipper/branding/logo.png"));
        let make_entry = |name: &str, icon: Option<&str>| {
            let mut entry = format!(
                "[Desktop Entry]\nType=Application\nName={name}\nComment=Local voice dictation\nExec=\"{escaped}\"\nNoDisplay=true\nTerminal=false\nCategories=Utility;\n"
            );
            if let Some(icon) = icon {
                entry.push_str(&format!("Icon={icon}\n"));
            }
            entry
        };
        let dipper_plain = make_entry("Dipper", None);
        let dipper_branded = make_entry("Dipper", Some(&legacy_icon_name));
        let feder_dipper_branded = make_entry("Feder", Some(&legacy_icon_name));
        let feder_plain = make_entry("Feder", None);
        let branded = make_entry("Feder", Some(&icon_name));
        let recognized = [
            &dipper_plain,
            &dipper_branded,
            &feder_dipper_branded,
            &feder_plain,
            &branded,
        ];
        let previous = if path.exists() {
            Some(fs::read_to_string(&path)?)
        } else {
            None
        };
        if previous
            .as_deref()
            .is_some_and(|content| !recognized.iter().any(|entry| entry.as_str() == content))
        {
            return Ok(());
        }
        fs::create_dir_all(&brand_dir)?;
        if fs::read(&icon).ok().as_deref() != Some(include_bytes!("../../../Logo.png").as_slice()) {
            atomic_write(&icon, include_bytes!("../../../Logo.png"))?;
        }
        if previous.as_deref() != Some(&branded) {
            atomic_write(&path, branded.as_bytes())?;
        }
        let old_path = applications.join("io.github.KyleDerZweite.dipper.desktop");
        if old_path.exists()
            && fs::read_to_string(&old_path)
                .is_ok_and(|content| recognized.iter().any(|entry| entry.as_str() == content))
        {
            let _ = fs::remove_file(&old_path);
        }
        // Keep the executable-name alias for older GTK sessions and pinned
        // launchers. New Wayland windows use the full desktop ID above.
        let alias = applications.join("feder.desktop");
        if !alias.exists()
            || fs::read_to_string(&alias).is_ok_and(|entry| {
                [
                    &dipper_plain,
                    &dipper_branded,
                    &feder_dipper_branded,
                    &feder_plain,
                ]
                .iter()
                .any(|known| **known == entry)
            })
        {
            atomic_write(&alias, branded.as_bytes())?;
        }
        let old_alias = applications.join("dipper.desktop");
        if old_alias.exists()
            && fs::read_to_string(&old_alias).is_ok_and(|entry| {
                [&dipper_plain, &dipper_branded, &feder_dipper_branded]
                    .iter()
                    .any(|known| **known == entry)
            })
        {
            let _ = fs::remove_file(&old_alias);
        }
        Ok(())
    }

    pub fn private_directories(&self) -> Result<()> {
        for path in [&self.data, &self.state] {
            fs::create_dir_all(path)?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
}

// Pre-rename installs used DIPPER_* variables and a dipper/app directory.
// Keep reading both until the local data has been moved to feder/; the
// current feder/app location wins whenever it exists.
fn app_storage_dir(
    home: &std::path::Path,
    suffix: &str,
    xdg_var: &str,
    fallback_base: &str,
) -> PathBuf {
    if let Some(value) =
        env::var_os(format!("FEDER_{suffix}")).or_else(|| env::var_os(format!("DIPPER_{suffix}")))
    {
        return PathBuf::from(value);
    }
    let base = env::var_os(xdg_var)
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(fallback_base));
    let current = base.join("feder/app");
    let legacy = base.join("dipper/app");
    if !current.exists() && legacy.exists() {
        legacy
    } else {
        current
    }
}

fn atomic_write(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().context("branding destination directory")?;
    let temporary = parent.join(format!(".feder-branding-{}", uuid::Uuid::new_v4()));
    let result = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        fs::File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}
