use goggins::creds;
use goggins::paths::Paths;

#[test]
fn creds_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));

    creds::set(&p, "probe", "v").expect("systemd-creds --user must work on this machine");
    assert!(dir.path().join("creds/probe.cred").is_file());
    assert_eq!(creds::get(&p, "probe").unwrap(), "v");

    assert!(creds::set(&p, "../x", "v").is_err());
    assert!(creds::get(&p, "../x").is_err());
}
