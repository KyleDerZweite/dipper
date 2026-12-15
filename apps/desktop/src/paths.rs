use anyhow::{Context, Result, ensure};
#[cfg(unix)]
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::{
    env,
    fs::{self, OpenOptions},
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
        #[cfg(unix)]
        let runtime = PathBuf::from(
            env::var_os("XDG_RUNTIME_DIR").context("XDG_RUNTIME_DIR is unavailable")?,
        );
        #[cfg(windows)]
        let runtime = env::temp_dir();
        ensure!(runtime.is_absolute(), "runtime directory must be absolute");
        let mut opts = OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        opts.mode(0o600);
        let lock = opts.open(runtime.join("feder-app.lock"))?;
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
        let executable = env::current_exe()?;
        let bin = executable
            .parent()
            .context("application executable directory")?;
        #[cfg(unix)]
        let (data, state) = {
            let home = PathBuf::from(env::var_os("HOME").context("HOME is unavailable")?);
            let data = app_storage_dir(&home, "DATA_DIR", "XDG_DATA_HOME", ".local/share");
            let state = app_storage_dir(&home, "STATE_DIR", "XDG_STATE_HOME", ".local/state");
            (data, state)
        };
        #[cfg(windows)]
        let (data, state) = {
            let portable = bin.join("portable.flag").exists() || bin.join("feder-data").is_dir();
            let base = if portable {
                bin.join("feder-data")
            } else {
                env::var_os("LOCALAPPDATA")
                    .map(PathBuf::from)
                    .or_else(|| {
                        env::var_os("USERPROFILE").map(|h| PathBuf::from(h).join("AppData\\Local"))
                    })
                    .context("LOCALAPPDATA is unavailable")?
                    .join("Feder")
            };
            let data = env::var_os("FEDER_DATA_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| base.join("data"));
            let state = env::var_os("FEDER_STATE_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| base.join("state"));
            (data, state)
        };
        ensure!(
            data.is_absolute() && state.is_absolute(),
            "application storage paths must be absolute"
        );
        let worker_name = if cfg!(windows) {
            "feder-worker.exe"
        } else {
            "feder-worker"
        };
        let clipboard_name = if cfg!(windows) {
            "feder-clipboard.exe"
        } else {
            "feder-clipboard"
        };
        Ok(Self {
            settings: data.join("settings.json"),
            data,
            state,
            worker: bin.join(worker_name),
            clipboard_helper: bin.join(clipboard_name),
        })
    }

    #[cfg(not(unix))]
    pub fn ensure_desktop_identity(&self) -> Result<()> {
        Ok(())
    }

    #[cfg(unix)]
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
        // Upgrade only our exact previous development entry. Installed or
        // user-edited entries remain owned by their installer/user.
        let make_entry = |name: &str, icon: Option<&str>| {
            let mut entry = format!(
                "[Desktop Entry]\nType=Application\nName={name}\nComment=Local voice dictation\nExec=\"{escaped}\"\nNoDisplay=true\nTerminal=false\nCategories=Utility;\n"
            );
            if let Some(icon) = icon {
                entry.push_str(&format!("Icon={icon}\n"));
            }
            entry
        };
        let feder_plain = make_entry("Feder", None);
        let branded = make_entry("Feder", Some(&icon_name));
        let recognized = [&feder_plain, &branded];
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
        // Keep the executable-name alias for older GTK sessions and pinned
        // launchers. New Wayland windows use the full desktop ID above.
        let alias = applications.join("feder.desktop");
        if !alias.exists()
            || fs::read_to_string(&alias)
                .is_ok_and(|entry| [&feder_plain].iter().any(|known| **known == entry))
        {
            atomic_write(&alias, branded.as_bytes())?;
        }
        Ok(())
    }

    pub fn private_directories(&self) -> Result<()> {
        for path in [&self.data, &self.state] {
            fs::create_dir_all(path)?;
            #[cfg(unix)]
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
        Ok(())
    }
}

#[cfg(unix)]
fn app_storage_dir(
    home: &std::path::Path,
    suffix: &str,
    xdg_var: &str,
    fallback_base: &str,
) -> PathBuf {
    if let Some(value) = env::var_os(format!("FEDER_{suffix}")) {
        return PathBuf::from(value);
    }
    env::var_os(xdg_var)
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(fallback_base))
        .join("feder/app")
}

#[cfg(unix)]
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
