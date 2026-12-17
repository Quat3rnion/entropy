use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(crate) fn write(name: &str, bytes: &str) -> io::Result<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    publish(root, name, bytes)
}

fn publish(root: &Path, name: &str, bytes: &str) -> io::Result<PathBuf> {
    let mut dir = root.to_owned();
    for part in ["target", "entropy-contracts"] {
        dir.push(part);
        match fs::create_dir(&dir) {
            Ok(()) => {}
            Err(e)
                if e.kind() == io::ErrorKind::AlreadyExists && dir.symlink_metadata()?.is_dir() => {
            }
            Err(e) => return Err(e),
        }
    }
    // Replace the directory entry, never truncate a linked file or expose a partial document.
    let path = dir.join(name);
    let tmp = dir.join(uuid::Uuid::new_v4().to_string());
    let mut file = fs::File::create_new(&tmp)?;
    let result = file.write_all(bytes.as_bytes());
    drop(file);
    if let Err(e) = result.and_then(|_| fs::rename(&tmp, &path)) {
        let _ = fs::remove_file(tmp);
        return Err(e);
    }
    Ok(path)
}

#[cfg(all(test, unix))]
#[test]
fn contract_output_does_not_follow_links() {
    use std::os::unix::fs::symlink;
    let root = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
    let outside = root.join("outside");
    fs::create_dir_all(&outside).unwrap();
    let target = root.join("target");
    symlink(&outside, &target).unwrap();
    assert!(publish(&root, "spec.json", "new").is_err());
    assert!(outside.read_dir().unwrap().next().is_none());
    fs::remove_file(&target).unwrap();
    publish(&root, "spec.json", "original").unwrap();
    let file = target.join("entropy-contracts/spec.json");
    fs::remove_file(&file).unwrap();
    let other = outside.join("other");
    fs::write(&other, "keep").unwrap();
    symlink(&other, &file).unwrap();
    publish(&root, "spec.json", "new").unwrap();
    assert_eq!(fs::read_to_string(other).unwrap(), "keep");
    assert_eq!(fs::read_to_string(file).unwrap(), "new");
    fs::remove_dir_all(root).unwrap();
}
