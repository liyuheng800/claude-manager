use std::ffi::{OsStr, OsString};
use std::fs::OpenOptions;
use std::io::{self, Read};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::bounded::run_bounded;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SigningIdentity([u8; 32]);

impl SigningIdentity {
    pub fn for_signed_file(path: &Path) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::Error::other("invalid signed path"));
        }
        verified_identity(path.as_os_str())
    }

    pub fn current() -> io::Result<Self> {
        verified_identity(OsStr::new(&std::process::id().to_string()))
    }

    /// Production browser components share the daemon's signer. The ad-hoc dev bundle
    /// ships the original v0.1.54 browser and launcher and pins their leaf certificate.
    pub fn for_bundled_browser() -> io::Result<Self> {
        #[cfg(not(feature = "dev-bundle"))]
        {
            Self::current()
        }
        #[cfg(feature = "dev-bundle")]
        {
            Ok(Self([
                0xe1, 0x50, 0x52, 0x19, 0x82, 0xa6, 0xaa, 0x9d, 0xae, 0x94, 0xa8, 0x1d, 0xb7, 0xf6,
                0x28, 0x4c, 0x19, 0xdc, 0xee, 0xcb, 0xa7, 0x73, 0xce, 0x1f, 0x77, 0xb4, 0x6a, 0x47,
                0x30, 0xa2, 0x7a, 0xb5,
            ]))
        }
    }

    pub fn verify(&self, path: &Path) -> io::Result<()> {
        if Self::for_signed_file(path)? != *self {
            return Err(io::Error::other("browser code signing identity mismatch"));
        }
        Ok(())
    }
}

fn verified_identity(target: &OsStr) -> io::Result<SigningIdentity> {
    // Security.framework's lazy libnotify initialization races with fork in a multithreaded host.
    // Keep code-signing work in the system verifier while retaining the sealed spawn path.
    codesign(&[
        "--verify".into(),
        "--deep".into(),
        "--strict".into(),
        target.to_owned(),
    ])?;
    let directory = tempfile::Builder::new()
        .prefix("cm-code-signature-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()?;
    let prefix = directory.path().join("certificate-");
    let mut extract = OsString::from("--extract-certificates=");
    extract.push(prefix);
    codesign(&["--display".into(), extract, target.to_owned()])?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(directory.path().join("certificate-0"))?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || !(1..=65536).contains(&metadata.len()) {
        return Err(io::Error::other("invalid code signing certificate"));
    }
    let mut certificate = Vec::with_capacity(metadata.len() as usize);
    file.take(65537).read_to_end(&mut certificate)?;
    if certificate.len() as u64 != metadata.len() {
        return Err(io::Error::other("code signing certificate changed"));
    }
    Ok(SigningIdentity(Sha256::digest(certificate).into()))
}

fn codesign(arguments: &[OsString]) -> io::Result<()> {
    let mut command = Command::new("/usr/bin/codesign");
    command
        .args(arguments)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LANG", "C");
    let result = run_bounded(command, Duration::from_secs(30), 65536).map_err(io::Error::other)?;
    if !result.status.success() {
        return Err(io::Error::other(format!(
            "code signature verification failed ({})",
            result.status
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_real_system_signature_and_rejects_unsigned_bytes() {
        let signer = SigningIdentity::for_signed_file(Path::new("/bin/sh")).unwrap();
        signer.verify(Path::new("/bin/sh")).unwrap();
        let file = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(file.path(), b"unsigned bytes").unwrap();
        assert!(signer.verify(file.path()).is_err());
    }

    #[test]
    fn rejects_relative_paths_before_starting_verification() {
        assert!(SigningIdentity::for_signed_file(Path::new("relative")).is_err());
    }
}
