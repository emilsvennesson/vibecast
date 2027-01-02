use std::{
    io::Write,
    process::{Command, Stdio},
};
pub fn pcm(format: &str, data: &[u8]) -> Vec<u8> {
    let mut child = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "pipe",
            "-f",
            format,
            "-i",
            "pipe:0",
            "-f",
            "f32le",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdin.take().unwrap();
    let result = std::thread::scope(|scope| {
        scope.spawn(move || pipe.write_all(data).unwrap());
        child.wait_with_output().unwrap()
    });
    assert!(result.status.success());
    result.stdout
}
