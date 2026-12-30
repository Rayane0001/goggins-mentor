use std::fs::{self, Permissions};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::Duration;

use goggins::memory;
use goggins::paths::Paths;

const TOKEN: &str = "test-cli-token";
const ANSWER: &str = "Noted. See core.md:1";
const FAKE_AGY: &str = r#"#!/bin/sh
jq -nc '{event:"result",result:{status:"SUCCESS",response:"Noted. See core.md:1"}}'
"#;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn cli(dir: &Path, addr: SocketAddr, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_goggins"))
        .args(args)
        .env("GOGGINS_DATA", dir.join("data"))
        .env("GOGGINS_CREDS", dir.join("creds"))
        .env("GOGGINS_ADDR", addr.to_string())
        .env("GOGGINS_TOKEN", TOKEN)
        .output()
        .unwrap()
}

#[test]
fn cli_ask_prints_answer() {
    let dir = tempfile::tempdir().unwrap();
    let p = Paths::at(&dir.path().join("data"), &dir.path().join("creds"));
    memory::init(&p).unwrap();

    let agy = dir.path().join("fake-agy.sh");
    fs::write(&agy, FAKE_AGY).unwrap();
    fs::set_permissions(&agy, Permissions::from_mode(0o755)).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);

    let child = Command::new(env!("CARGO_BIN_EXE_goggins"))
        .arg("serve")
        .env("GOGGINS_DATA", &p.data)
        .env("GOGGINS_CREDS", &p.creds)
        .env("GOGGINS_AGY", &agy)
        .env("GOGGINS_ADDR", addr.to_string())
        .env("GOGGINS_TOKEN", TOKEN)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let _server = Server(child);

    for _ in 0..100 {
        if TcpStream::connect(addr).is_ok() {
            break;
        }
        thread::sleep(Duration::from_millis(25));
    }

    let ask = cli(dir.path(), addr, &["ask", "hello"]);
    assert!(
        ask.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&ask.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&ask.stdout).trim(), ANSWER);

    let act = cli(dir.path(), addr, &["activity"]);
    assert!(
        act.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&act.stderr)
    );
    let stdout = String::from_utf8_lossy(&act.stdout);
    assert!(stdout.contains("answered"), "activity: {stdout}");
}
