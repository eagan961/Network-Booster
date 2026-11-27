use std::{
    collections::HashMap,
    fs,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

pub struct Process {
    pub id: String,
    pub name: String,
    pub pid: u32,
    pub uid: u32,
}

fn stable_scope(cgroup: &str) -> Option<(String, String)> {
    let path = cgroup.lines().find_map(|l| l.strip_prefix("0::"))?;
    for part in path.split('/').rev() {
        if let Some(snap) = part.strip_prefix("snap.").and_then(|s| {
            s.strip_suffix(".scope")
                .or_else(|| s.strip_suffix(".service"))
        }) {
            let app = snap.split('-').next().unwrap_or(snap);
            return Some((format!("snap:{app}"), app.to_owned()));
        }
        if let Some(scope) = part
            .strip_prefix("app-flatpak-")
            .and_then(|s| s.strip_suffix(".scope"))
        {
            let (app, instance) = scope.rsplit_once('-')?;
            if !instance.is_empty() && instance.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Some((format!("flatpak:{app}"), app.to_owned()));
            }
        }
    }
    None
}

fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn identity(dir: &Path, exe: &Path, uid: u32) -> (String, String) {
    let decorate = |(key, label): (String, String)| (format!("{uid}:{key}"), label);
    if let Some(id) = fs::read_to_string(dir.join("cgroup"))
        .ok()
        .and_then(|cg| stable_scope(&cg))
    {
        return decorate(id);
    }
    let base = name(exe);
    if base.starts_with("wine") || base.ends_with(".exe") {
        // Wine loader argv may contain credentials after the executable. Read a
        // bounded prefix and keep only the Windows executable path.
        let mut args = Vec::new();
        if let Ok(f) = fs::File::open(dir.join("cmdline")) {
            let _ = f.take(8192).read_to_end(&mut args);
            if let Some(win) = args
                .split(|b| *b == 0)
                .take(3)
                .filter_map(|s| std::str::from_utf8(s).ok())
                .find(|s| s.to_ascii_lowercase().ends_with(".exe"))
            {
                let label = win.rsplit(['/', '\\']).next().unwrap_or(win);
                return decorate((format!("wine:{}", win.to_lowercase()), label.to_owned()));
            }
        }
    }
    // AppImage temporary mount suffixes change between launches. Scope this
    // fallback to the executable's path within the mount and its bundle prefix.
    if let Some(mount) = exe.to_str().and_then(|s| s.strip_prefix("/tmp/.mount_")) {
        if let Some((bundle, inner)) = mount.split_once('/') {
            let suffix = bundle.len().saturating_sub(6);
            if let Some(prefix) = bundle.get(..suffix) {
                return decorate((format!("appimage:{prefix}/{inner}"), base));
            }
        }
    }
    decorate((format!("exe:{}", exe.display()), base))
}

#[derive(Default)]
pub struct Inventory {
    cache: HashMap<u32, (u64, PathBuf, String, String, u32)>,
}

impl Inventory {
    pub fn read(&mut self) -> io::Result<(Vec<Process>, usize)> {
        let mut result = Vec::new();
        let mut inaccessible = 0;
        let mut current = HashMap::new();
        for entry in fs::read_dir("/proc")?.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            let dir = entry.path();
            let Ok(meta) = entry.metadata() else { continue };
            let exe = match fs::read_link(dir.join("exe")) {
                Ok(exe) => exe,
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                    inaccessible += 1;
                    let Ok(comm) = fs::read_to_string(dir.join("comm")) else {
                        continue;
                    };
                    let label = comm.trim_end().to_string();
                    result.push(Process {
                        pid,
                        uid: meta.uid(),
                        id: format!("{}:restricted:{label}", meta.uid()),
                        name: label,
                    });
                    continue;
                }
                Err(_) => continue, // kernel threads and exited processes
            };
            // proc directory inode distinguishes a reused pid. Re-read executable
            // each time to detect execve within an existing process.
            let value = match self.cache.remove(&pid) {
                Some(v) if v.0 == meta.ino() && v.1 == exe && v.4 == meta.uid() => v,
                _ => {
                    let (id, name) = identity(&dir, &exe, meta.uid());
                    (meta.ino(), exe, id, name, meta.uid())
                }
            };
            result.push(Process {
                pid,
                id: value.2.clone(),
                name: value.3.clone(),
                uid: meta.uid(),
            });
            current.insert(pid, value);
        }
        self.cache = current;
        Ok((result, inaccessible))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn flatpak_scope_survives_restart() {
        let a = stable_scope("0::/user.slice/app-flatpak-org.mozilla.firefox-320.scope/cgroup");
        assert_eq!(
            a,
            stable_scope("0::/other/app-flatpak-org.mozilla.firefox-438.scope")
        );
        assert_eq!(a.unwrap().0, "flatpak:org.mozilla.firefox");
    }
}
