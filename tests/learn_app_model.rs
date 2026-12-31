//! learn-app's speech model is linked, not downloaded again, and only when it is whole.
use std::fs;
use std::path::Path;

use goggins::learn_app_model::adopt;
use learn_voice::model::{MODEL_FILES, model_path};

fn model_in(root: &Path, sizes: impl Fn(u64) -> u64) {
    let d = model_path(root);
    fs::create_dir_all(&d).unwrap();
    for f in MODEL_FILES {
        // Sparse: the full sizes cost no disk.
        fs::File::create(d.join(f.local_name)).unwrap().set_len(sizes(f.size)).unwrap();
    }
}

#[test]
fn adopts_a_whole_copy_by_hard_link_and_nothing_else() {
    let (from, dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    model_in(from.path(), |s| s - 1);
    assert!(!adopt(dir.path(), from.path()).unwrap(), "took a truncated copy");
    assert!(!model_path(dir.path()).exists());

    model_in(from.path(), |s| s);
    assert!(adopt(dir.path(), from.path()).unwrap());
    assert!(matches!(learn_voice::model_status(dir.path()), learn_voice::ModelStatus::Ready));
    use std::os::unix::fs::MetadataExt;
    let first = MODEL_FILES[0].local_name;
    let ino = |root: &Path| fs::metadata(model_path(root).join(first)).unwrap().ino();
    assert_eq!(ino(dir.path()), ino(from.path()), "copied instead of linked");
    assert!(!adopt(dir.path(), from.path()).unwrap(), "adopted over an installed model");
}
