use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use cm_platform::code_signature::SigningIdentity;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::browser::core_check::{self, Problem};

const MANIFEST: &str = "Chromium.app/Contents/Resources/cm-browser-manifest.json";
const MAIN: &str = "Chromium.app/Contents/MacOS/Chromium";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u8,
    platform: String,
    fingerprint_algorithm: u32,
    spawn_broker: u8,
    network_ipc: u8,
    #[serde(default)]
    devtools_ipc: u8,
    #[serde(default)]
    local_services_gate: u8,
    #[serde(default)]
    profile_crypto: u8,
    #[serde(default)]
    profile_rekey: u8,
    #[serde(default)]
    lan_access: u8,
    gate_build: bool,
    chromium_version: String,
    source_revision: String,
    files: Vec<Entry>,
    helpers: Vec<Helper>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    path: String,
    size: u64,
    sha256: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Helper {
    path: String,
    role: String,
}

#[derive(Clone, PartialEq, Eq)]
struct Stamp {
    device: u64,
    inode: u64,
    size: u64,
    mode: u32,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<&Metadata> for Stamp {
    fn from(value: &Metadata) -> Self {
        Self {
            device: value.dev(),
            inode: value.ino(),
            size: value.size(),
            mode: value.mode(),
            modified: (value.mtime(), value.mtime_nsec()),
            changed: (value.ctime(), value.ctime_nsec()),
        }
    }
}

pub(super) struct Bundle {
    pub(super) fingerprint_algorithm: u32,
    pub(super) local_services: super::super::local_services::CoreGate,
    pub(super) devtools: bool,
    /// The core shows our LAN notice and knows the broker's LAN error names.
    pub(super) lan_access: bool,
    pub(super) diagnostic: bool,
    pub(super) profile_crypto: bool,
    pub(super) profile_rekey: bool,
    pub(super) root: PathBuf,
    pub(super) main: PathBuf,
    pub(super) launcher: PathBuf,
    helpers: BTreeMap<PathBuf, String>,
    stamps: BTreeMap<PathBuf, Stamp>,
    links: BTreeMap<PathBuf, (PathBuf, Stamp)>,
    signer: SigningIdentity,
}

impl Bundle {
    pub(super) fn installed() -> io::Result<Self> {
        let executable = std::env::current_exe()?.canonicalize()?;
        let programs = executable
            .parent()
            .ok_or_else(|| io::Error::from(Problem::FileList))?;
        let root = programs.join("../Resources/browser").canonicalize()?;
        Self::load(
            &root,
            &programs.join("cm-browser-launcher"),
            SigningIdentity::for_bundled_browser()?,
            false,
        )
    }

    pub(super) fn load(
        root: &Path,
        launcher: &Path,
        signer: SigningIdentity,
        allow_gate: bool,
    ) -> io::Result<Self> {
        let root = root.canonicalize()?;
        let launcher = launcher.canonicalize()?;
        let manifest_path = root.join(MANIFEST);
        let manifest_stamp = stamp(&root, &manifest_path)?;
        let main_stamp = stamp(&root, &root.join(MAIN))?;
        let launcher_stamp = stamp(&root, &launcher)?;
        let signature_path = root.join("Chromium.app/Contents/_CodeSignature/CodeResources");
        let signature_stamp = stamp(&root, &signature_path)?;
        let bytes = read(&root, &manifest_path, 4 * 1024 * 1024)?;
        let manifest: Manifest =
            serde_json::from_slice(&bytes).map_err(|_| io::Error::from(Problem::FileList))?;
        if manifest.version != 1
            || manifest.platform != "macos-arm64"
            || !cm_store::is_supported_browser_fingerprint_version(manifest.fingerprint_algorithm)
            || manifest.spawn_broker != 1
            || manifest.network_ipc != 1
            || manifest.devtools_ipc > 1
            || manifest.local_services_gate > 1
            || manifest.lan_access > 1
            || manifest.profile_crypto > 1
            || manifest.profile_rekey > 1
            || manifest.profile_rekey > manifest.profile_crypto
            || (!allow_gate && manifest.gate_build)
            || manifest.chromium_version.len() > 64
            || manifest.source_revision.len() != 40
            || !manifest
                .source_revision
                .bytes()
                .all(|value| value.is_ascii_hexdigit())
            || manifest.files.is_empty()
            || manifest.files.len() > 10000
            || manifest.helpers.len() > 16
        {
            return Err(Problem::FileList.into());
        }
        verify(&signer, &root, &root.join("Chromium.app"))?;
        verify(&signer, &root, &launcher)?;
        for (path, before) in [
            (root.join(MAIN), &main_stamp),
            (launcher.clone(), &launcher_stamp),
            (signature_path.clone(), &signature_stamp),
        ] {
            if stamp(&root, &path)? != *before {
                return Err(Problem::Changed(core_check::name(&root, &path)).into());
            }
        }
        if stamp(&root, &manifest_path)? != manifest_stamp
            || read(&root, &manifest_path, 4 * 1024 * 1024)? != bytes
        {
            return Err(Problem::Changed(core_check::name(&root, &manifest_path)).into());
        }
        let mut files = BTreeSet::new();
        let mut links = BTreeMap::new();
        scan(&root, &root, &mut files, &mut links, 0)?;
        let mut expected = BTreeSet::new();
        let mut stamps = BTreeMap::new();
        stamps.insert(launcher.clone(), launcher_stamp);
        for entry in manifest.files {
            let relative = relative(&entry.path)?;
            if !expected.insert(relative.clone())
                || entry.sha256.len() != 64
                || entry.size > 2 * 1024 * 1024 * 1024
            {
                return Err(Problem::FileList.into());
            }
            let path = root.join(&relative);
            let before = stamp(&root, &path)?;
            if before.size != entry.size || hash(&root, &path)? != entry.sha256 {
                return Err(Problem::Mismatch(core_check::name(&root, &path)).into());
            }
            if stamp(&root, &path)? != before {
                return Err(Problem::Changed(core_check::name(&root, &path)).into());
            }
            stamps.insert(path, before);
        }
        for (excluded, original) in [
            (MANIFEST, manifest_stamp),
            (MAIN, main_stamp),
            (
                "Chromium.app/Contents/_CodeSignature/CodeResources",
                signature_stamp,
            ),
        ] {
            files.remove(Path::new(excluded));
            stamps.insert(root.join(excluded), original);
        }
        let spelled = |names: Vec<&PathBuf>| -> Vec<String> {
            names
                .into_iter()
                .map(|name| core_check::name(Path::new(""), name))
                .collect()
        };
        if let Some(problem) = Problem::extra(&spelled(files.difference(&expected).collect())) {
            return Err(problem.into());
        }
        if let Some(problem) = Problem::missing(&spelled(expected.difference(&files).collect())) {
            return Err(problem.into());
        }
        let mut helpers = BTreeMap::new();
        for helper in manifest.helpers {
            if !matches!(helper.role.as_str(), "renderer" | "gpu-process" | "utility") {
                return Err(Problem::FileList.into());
            }
            let path = root.join(relative(&helper.path)?);
            if !stamps.contains_key(&path) || helpers.insert(path.clone(), helper.role).is_some() {
                return Err(Problem::FileList.into());
            }
            verify(&signer, &root, &path)?;
        }
        if !["renderer", "gpu-process", "utility"]
            .iter()
            .all(|role| helpers.values().any(|value| value == role))
        {
            return Err(Problem::FileList.into());
        }
        let bundle = Self {
            fingerprint_algorithm: manifest.fingerprint_algorithm,
            local_services: super::super::local_services::CoreGate::from_manifest_version(
                manifest.local_services_gate,
            ),
            devtools: manifest.devtools_ipc == 1,
            lan_access: manifest.lan_access == 1,
            diagnostic: manifest.gate_build,
            profile_crypto: manifest.profile_crypto == 1,
            profile_rekey: manifest.profile_rekey == 1,
            main: root.join(MAIN),
            root,
            launcher,
            helpers,
            stamps,
            links,
            signer,
        };
        bundle.unchanged()?;
        Ok(bundle)
    }

    pub(super) fn helper(
        &self,
        path: &Path,
        role: &str,
        sandbox: Option<&str>,
    ) -> io::Result<PathBuf> {
        let path = path.canonicalize()?;
        if !path.starts_with(&self.root) {
            return Err(io::Error::other("unrecognized browser helper path"));
        }
        let expected = self
            .helpers
            .get(&path)
            .ok_or_else(|| io::Error::other("unrecognized browser helper path"))?;
        // Chromium also uses the default helper for GPU and the renderer helper for JIT services.
        if !super::helper_roles::allowed(expected, role, sandbox) {
            return Err(io::Error::other(format!(
                "browser helper role mismatch: requested {role:?}, expected {expected:?}"
            )));
        }
        self.unchanged()?;
        self.signer.verify(&path)?;
        self.unchanged()?;
        Ok(path)
    }

    pub(super) fn unchanged(&self) -> io::Result<()> {
        for (path, (target, metadata)) in &self.links {
            let unreadable = |error| core_check::at(&self.root, path, error);
            if fs::read_link(path).map_err(unreadable)? != *target
                || Stamp::from(&fs::symlink_metadata(path).map_err(unreadable)?) != *metadata
            {
                return Err(self.changed(path));
            }
        }
        for (path, expected) in &self.stamps {
            if stamp(&self.root, path)? != *expected {
                return Err(self.changed(path));
            }
        }
        Ok(())
    }

    fn changed(&self, path: &Path) -> io::Error {
        Problem::Changed(core_check::name(&self.root, path)).into()
    }
}

/// A code signature check whose failure names the program inside the core.
fn verify(signer: &SigningIdentity, root: &Path, path: &Path) -> io::Result<()> {
    signer.verify(path).map_err(|error| {
        if error.kind() == io::ErrorKind::NotFound {
            core_check::at(root, path, error)
        } else {
            Problem::Signature(core_check::name(root, path)).into()
        }
    })
}

fn relative(value: &str) -> io::Result<PathBuf> {
    let path = Path::new(value);
    if value.is_empty()
        || value.len() > 1024
        || path.is_absolute()
        || !path
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
    {
        return Err(Problem::FileList.into());
    }
    Ok(path.to_path_buf())
}

/// A plain file nobody but its owner may change.
fn stamp(root: &Path, path: &Path) -> io::Result<Stamp> {
    let metadata = fs::symlink_metadata(path).map_err(|error| core_check::at(root, path, error))?;
    if metadata.file_type().is_symlink() {
        return Err(Problem::Link(core_check::name(root, path)).into());
    }
    if !metadata.is_file() || metadata.mode() & 0o022 != 0 {
        return Err(Problem::Unsupported(core_check::name(root, path)).into());
    }
    Ok(Stamp::from(&metadata))
}

fn file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
}

fn read(root: &Path, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    file(path)
        .and_then(|file| file.take(limit + 1).read_to_end(&mut bytes))
        .map_err(|error| core_check::at(root, path, error))?;
    if bytes.len() as u64 > limit {
        return Err(Problem::FileList.into());
    }
    Ok(bytes)
}

fn hash(root: &Path, path: &Path) -> io::Result<String> {
    let mut digest = Sha256::new();
    let mut input = file(path).map_err(|error| core_check::at(root, path, error))?;
    let mut buffer = [0u8; 65536];
    loop {
        let size = input
            .read(&mut buffer)
            .map_err(|error| core_check::at(root, path, error))?;
        if size == 0 {
            break;
        }
        digest.update(&buffer[..size]);
    }
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn scan(
    root: &Path,
    directory: &Path,
    files: &mut BTreeSet<PathBuf>,
    links: &mut BTreeMap<PathBuf, (PathBuf, Stamp)>,
    depth: usize,
) -> io::Result<()> {
    if depth > 32 || files.len() > 10000 {
        return Err(Problem::Unsupported(core_check::name(root, directory)).into());
    }
    let entries =
        fs::read_dir(directory).map_err(|error| core_check::at(root, directory, error))?;
    for entry in entries {
        let entry = entry.map_err(|error| core_check::at(root, directory, error))?;
        let path = entry.path();
        let unreadable = |error| core_check::at(root, &path, error);
        let kind = entry.file_type().map_err(unreadable)?;
        if kind.is_symlink() {
            // A link that leads out of the core, or nowhere.
            if !path
                .canonicalize()
                .is_ok_and(|target| target.starts_with(root))
            {
                return Err(Problem::Link(core_check::name(root, &path)).into());
            }
            links.insert(
                path.clone(),
                (
                    fs::read_link(&path).map_err(unreadable)?,
                    Stamp::from(&fs::symlink_metadata(&path).map_err(unreadable)?),
                ),
            );
        } else if kind.is_dir() {
            scan(root, &path, files, links, depth + 1)?;
        } else if kind.is_file() {
            let relative = path.strip_prefix(root).map_err(|_| {
                io::Error::from(Problem::Unsupported(core_check::name(root, &path)))
            })?;
            files.insert(relative.to_path_buf());
        } else {
            return Err(Problem::Unsupported(core_check::name(root, &path)).into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires the installed signed browser components and dev-bundle feature"]
    fn check_development_browser_bundle() {
        let contents =
            PathBuf::from(std::env::var_os("CM_TEST_DEV_CONTENTS").expect("dev bundle Contents"));
        let signer = SigningIdentity::for_bundled_browser().unwrap();
        assert!(signer.verify(Path::new("/bin/sh")).is_err());
        Bundle::load(
            &contents.join("Resources/browser"),
            &contents.join("MacOS/cm-browser-launcher"),
            signer,
            false,
        )
        .expect("check signed browser core and inventory");
    }

    #[test]
    fn asset_names_cannot_escape_or_alias_the_inventory() {
        for path in ["", "/tmp/core", "../core", "core/../../tmp", "./core"] {
            assert!(relative(path).is_err(), "{path}");
        }
        assert!(relative("Chromium.app/Contents/MacOS/Chromium").is_ok());
    }
}
