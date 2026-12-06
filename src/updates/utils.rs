use std::{
    io::{Read, Seek},
    path::Path,
};

use super::UResult;
use zip::ZipArchive;

pub fn extract_build<P: AsRef<Path>, R: Read + Seek>(path: P, stream: R) -> UResult<()> {
    let mut archive = ZipArchive::new(stream)?;
    archive.extract(&path)?;

    // chmod +x Robust.Server
    #[cfg(target_family = "unix")]
    {
        let server_path = path.as_ref().join("Robust.Server");
        if std::fs::exists(&server_path).unwrap_or(false) {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = std::fs::metadata(&server_path)?.permissions();
            perms.set_mode(perms.mode() | 0o111);
            std::fs::set_permissions(server_path, perms)?;
        }
    }

    Ok(())
}

#[cfg(all(test, unix))]
mod test {
    use std::io::{Cursor, Write};

    use zip::{ZipWriter, write::SimpleFileOptions};

    #[test]
    fn build_cannot_link_outside_its_directory() {
        let outside = tempfile::tempdir().unwrap();
        let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("Robust.Server", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"#!/bin/sh\n").unwrap();
        zip.add_symlink(
            "escape",
            outside.path().to_str().unwrap(),
            SimpleFileOptions::default(),
        )
        .unwrap();
        let archive = zip.finish().unwrap().into_inner();

        let dest = tempfile::tempdir().unwrap();
        let _ = super::extract_build(dest.path(), Cursor::new(archive));
        let link = dest.path().join("escape");
        assert!(
            std::fs::read_link(&link).is_err(),
            "extraction created {} -> {:?}",
            link.display(),
            std::fs::read_link(&link)
        );
    }
}
