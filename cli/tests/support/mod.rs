#![allow(dead_code)]
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

pub const PROGRAM: &str = env!("CARGO_BIN_EXE_strfence");

/// Path of an example program, which `cargo test` builds next to the main one.
pub fn example(name: &str) -> PathBuf {
    let directory = PathBuf::from(PROGRAM).with_file_name("examples");
    directory.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

pub fn start(command: &mut Command, input: &[u8]) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let input = input.to_vec();
    // The program may stop reading early, which is not an error here.
    let writer = std::thread::spawn(move || drop(stdin.write_all(&input)));
    let output = child.wait_with_output().unwrap();
    writer.join().unwrap();
    output
}

pub fn strfence(args: &[&str], input: &str) -> Output {
    start(Command::new(PROGRAM).args(args), input.as_bytes())
}

#[track_caller]
pub fn stdout(output: &Output) -> &str {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    std::str::from_utf8(&output.stdout).unwrap()
}

#[track_caller]
pub fn fails(output: &Output, code: i32, message: &str) {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(code), "{stderr}");
    assert!(stderr.contains(message), "{stderr}");
    assert_eq!(output.stdout, b"");
}
