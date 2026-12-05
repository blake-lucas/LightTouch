//! The Tools view's Files tab over AFC: list a folder, make one, rename, delete (folders with what they hold), and copy
//! files and folders in and out with progress. The same functions serve the desktop's model and Android's helper.
use crate::afc::{Afc, Mode};
use crate::{Error, Result};
use std::path::{Path, PathBuf};

/// One entry of a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    pub directory: bool,
    pub link: bool,
    pub modified: Option<u64>,
}

/// `parent/name`, with one slash.
pub fn join(parent: &str, name: &str) -> String {
    if parent.ends_with('/') { format!("{parent}{name}") } else { format!("{parent}/{name}") }
}

/// A name the user typed for a new folder or a rename: one path component.
pub fn valid_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\0') && name.len() <= 255
}

/// A folder's entries, folders first, then by name (case-insensitive).
pub fn list(afc: &mut Afc, path: &str) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for name in afc.read_dir(path)? {
        let full = join(path, &name);
        // An entry that vanished or can't be read is still listed, as a file of unknown size.
        let info = afc.stat(&full).ok().flatten();
        entries.push(Entry {
            name,
            size: info.as_ref().map_or(0, |i| i.size),
            directory: info.as_ref().is_some_and(|i| i.directory),
            link: info.as_ref().is_some_and(|i| i.link),
            modified: info.and_then(|i| i.modified),
        });
    }
    entries
        .sort_by(|a, b| b.directory.cmp(&a.directory).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(entries)
}

/// Remove `path`, and everything in it when it's a folder.
pub fn remove_tree(afc: &mut Afc, path: &str) -> Result<()> {
    if afc.stat(path)?.is_some_and(|i| i.directory && !i.link) {
        for name in afc.read_dir(path)? {
            remove_tree(afc, &join(path, &name))?;
        }
    }
    afc.remove(path)
}

/// Bytes of the local files under `paths` (folders all the way down).
pub fn local_size(paths: &[PathBuf]) -> u64 {
    fn walk(path: &Path) -> u64 {
        match std::fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() => {
                std::fs::read_dir(path).map(|r| r.filter_map(|e| e.ok()).map(|e| walk(&e.path())).sum()).unwrap_or(0)
            }
            Ok(m) if m.is_file() => m.len(),
            _ => 0,
        }
    }
    paths.iter().map(|p| walk(p)).sum()
}

const CHUNK: usize = 1 << 20;

/// Copy local files and folders into the guest folder `into`. `progress` gets bytes copied and the total; false
/// cancels (a file cut short is removed).
pub fn upload(afc: &mut Afc, paths: &[PathBuf], into: &str, progress: &mut dyn FnMut(u64, u64) -> bool) -> Result<()> {
    let total = local_size(paths);
    let mut done = 0;
    for path in paths {
        upload_one(afc, path, into, &mut done, total, progress)?;
    }
    Ok(())
}

fn upload_one(
    afc: &mut Afc,
    path: &Path,
    into: &str,
    done: &mut u64,
    total: u64,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<()> {
    use std::io::Read;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).ok_or("a file without a name")?;
    let remote = join(into, &name);
    let meta = std::fs::symlink_metadata(path)?;
    if meta.is_dir() {
        afc.make_dir(&remote)?;
        let mut children: Vec<PathBuf> = std::fs::read_dir(path)?.filter_map(|e| e.ok().map(|e| e.path())).collect();
        children.sort();
        for child in children {
            upload_one(afc, &child, &remote, done, total, progress)?;
        }
        return Ok(());
    }
    if !meta.is_file() {
        return Ok(()); // links and devices aren't copied
    }
    let mut file = std::fs::File::open(path)?;
    let handle = afc.open(&remote, Mode::WriteOnly)?;
    let mut buffer = vec![0u8; CHUNK];
    let result = (|| {
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                return Ok(());
            }
            afc.write(handle, &buffer[..n])?;
            *done += n as u64;
            if !progress(*done, total) {
                return Err(Error("Cancelled.".into()));
            }
        }
    })();
    let closed = afc.close(handle);
    if result.is_err() {
        let _ = afc.remove(&remote);
    }
    result.and(closed)
}

/// Bytes of the guest files under `paths`.
pub fn remote_size(afc: &mut Afc, paths: &[String]) -> Result<u64> {
    let mut total = 0;
    for path in paths {
        match afc.stat(path)? {
            Some(i) if i.directory && !i.link => {
                let children: Vec<String> = afc.read_dir(path)?.into_iter().map(|n| join(path, &n)).collect();
                total += remote_size(afc, &children)?;
            }
            Some(i) => total += i.size,
            None => {}
        }
    }
    Ok(total)
}

/// Copy guest files and folders into the local folder `into` (a name taken there gets " 2", " 3"…). The paths
/// written, top level only.
pub fn download(
    afc: &mut Afc,
    paths: &[String],
    into: &Path,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Vec<PathBuf>> {
    let total = remote_size(afc, paths)?;
    let mut done = 0;
    let mut written = Vec::new();
    for path in paths {
        let name = path.rsplit('/').find(|p| !p.is_empty()).unwrap_or("file");
        let target = free_name(into, name);
        download_one(afc, path, &target, &mut done, total, progress)?;
        written.push(target);
    }
    Ok(written)
}

fn free_name(into: &Path, name: &str) -> PathBuf {
    let first = into.join(name);
    if !first.exists() {
        return first;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    (2..).map(|n| into.join(format!("{stem} {n}{ext}"))).find(|p| !p.exists()).unwrap()
}

fn download_one(
    afc: &mut Afc,
    remote: &str,
    local: &Path,
    done: &mut u64,
    total: u64,
    progress: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<()> {
    use std::io::Write;
    let Some(info) = afc.stat(remote)? else { return Ok(()) };
    if info.directory && !info.link {
        std::fs::create_dir_all(local)?;
        for name in afc.read_dir(remote)? {
            download_one(afc, &join(remote, &name), &local.join(&name), done, total, progress)?;
        }
        return Ok(());
    }
    let handle = afc.open(remote, Mode::ReadOnly)?;
    let partial = local.with_extension(format!(
        "{}lighttouch-part",
        local.extension().map(|e| format!("{}.", e.to_string_lossy())).unwrap_or_default()
    ));
    let result = (|| {
        let mut file = std::fs::File::create(&partial)?;
        loop {
            let chunk = afc.read(handle, CHUNK as u64)?;
            if chunk.is_empty() {
                break;
            }
            file.write_all(&chunk)?;
            *done += chunk.len() as u64;
            if !progress(*done, total) {
                return Err(Error("Cancelled.".into()));
            }
        }
        file.sync_all()?;
        drop(file);
        std::fs::rename(&partial, local)?;
        Ok(())
    })();
    let _ = afc.close(handle);
    if result.is_err() {
        let _ = std::fs::remove_file(&partial);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_joins() {
        assert_eq!(join("/", "a"), "/a");
        assert_eq!(join("/Documents", "a b"), "/Documents/a b");
        assert!(valid_name("New folder"));
        assert!(!valid_name("a/b"));
        assert!(!valid_name(".."));
        assert!(!valid_name("  "));
    }

    #[test]
    fn taken_names_get_a_number() {
        let dir = std::env::temp_dir().join(format!("lt-files-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), b"").unwrap();
        assert_eq!(free_name(&dir, "a.txt"), dir.join("a 2.txt"));
        assert_eq!(free_name(&dir, "b.txt"), dir.join("b.txt"));
    }
}
