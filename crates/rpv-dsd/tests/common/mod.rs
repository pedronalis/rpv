#![allow(dead_code)]
use rpv_core::{Demuxer, Result, StreamInfo};
use rpv_dsd::{Decoder, DffDemuxer, DsfDemuxer};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn data(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// Every fixture FFmpeg decodes, the SHA-256 of its `f32le` output and its sample count.
pub fn fixtures() -> Vec<(String, String, usize)> {
    std::fs::read_to_string(data("expected.sha256"))
        .unwrap()
        .lines()
        .map(|line| {
            let mut fields = line.split(' ');
            (
                fields.next().unwrap().to_owned(),
                fields.next().unwrap().to_owned(),
                fields.next().unwrap().parse().unwrap(),
            )
        })
        .collect()
}

/// The demuxer of `name`'s format over `bytes`.
pub fn demux_bytes(name: &str, bytes: Vec<u8>) -> Result<Box<dyn Demuxer>> {
    Ok(if name.ends_with(".dsf") {
        Box::new(DsfDemuxer::from_bytes(bytes)?)
    } else {
        Box::new(DffDemuxer::from_bytes(bytes)?)
    })
}

pub struct Dsd {
    pub info: StreamInfo,
    pub packets: Vec<Vec<u8>>,
    pub pts: Vec<i64>,
}

pub fn load_bytes(name: &str, bytes: Vec<u8>) -> Result<Dsd> {
    let mut demux = demux_bytes(name, bytes)?;
    let info = demux.streams()[0].clone();
    let (mut packets, mut pts) = (Vec::new(), Vec::new());
    while let Some(packet) = demux.read_packet()? {
        pts.push(packet.pts.unwrap());
        packets.push(packet.data);
    }
    Ok(Dsd { info, packets, pts })
}

pub fn load(name: &str) -> Dsd {
    load_bytes(name, std::fs::read(data(name)).unwrap()).unwrap()
}

impl Dsd {
    pub fn decoder(&self) -> Decoder {
        Decoder::new(&self.info).unwrap()
    }

    /// Every packet decoded by one decoder, as FFmpeg's raw `f32le` bytes.
    pub fn decode(&self) -> Vec<u8> {
        let mut decoder = self.decoder();
        self.packets
            .iter()
            .flat_map(|packet| decoder.decode_packet(packet))
            .flat_map(|s| s.to_le_bytes())
            .collect()
    }
}

pub fn sha256(bytes: &[u8]) -> String {
    let mut child = Command::new("sha256sum")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()[..64].to_owned()
}

/// FFmpeg's decode of `path` as `f32le`, if it succeeds.
pub fn try_ffmpeg(path: &Path) -> Option<Vec<u8>> {
    let output = Command::new(std::env::var_os("RPV_FFMPEG").unwrap_or_else(|| "ffmpeg".into()))
        .args(["-v", "error", "-nostdin", "-threads", "1", "-i"])
        .arg(path)
        .args(["-f", "f32le", "-"])
        .output()
        .unwrap();
    output.status.success().then_some(output.stdout)
}

/// FFmpeg's decode of `path` as `f32le`.
pub fn ffmpeg(path: &Path) -> Vec<u8> {
    try_ffmpeg(path).unwrap_or_else(|| panic!("ffmpeg failed on {}", path.display()))
}

pub fn assert_same(actual: &[u8], expected: &[u8], context: &str) {
    let first = actual.iter().zip(expected).position(|(a, b)| a != b);
    assert!(
        first.is_none() && actual.len() == expected.len(),
        "{context}: lengths {} vs {}, first difference at byte {first:?}",
        actual.len(),
        expected.len(),
    );
}

/// A scratch file under the target directory, removed on drop.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str, bytes: &[u8]) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/rpv-dsd-tests");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("{}-{name}", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
