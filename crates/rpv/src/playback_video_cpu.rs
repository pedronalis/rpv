//! Approved software decoders; the bridge remains the last backend.
use rpv_bridge::BridgeVideoDecoder;
use rpv_core::*;

trait Native: VideoDecoder {
    fn finish(&mut self) -> Result<()> {
        Ok(())
    }
}
impl Native for rpv_vp8::Decoder {}
impl Native for rpv_theora::Decoder {}
impl Native for rpv_prores::Decoder {}
impl Native for rpv_dnxhd::Decoder {}
impl Native for rpv_vp9sw::Decoder {}
impl Native for rpv_vc1::Decoder {
    fn finish(&mut self) -> Result<()> {
        self.drain()
    }
}
impl Native for rpv_mpeg2v::Decoder {
    fn finish(&mut self) -> Result<()> {
        self.drain()
    }
}
impl Native for rpv_mpeg4v::Decoder {
    fn finish(&mut self) -> Result<()> {
        self.drain()
    }
}
impl Native for rpv_hevcsw::Decoder {
    fn finish(&mut self) -> Result<()> {
        self.drain()
    }
}

/// Fixed like VP9: the player must not depend on `RPV_THREADS`.
const HEVC_THREADS: usize = 4;

enum Inner {
    Native(Box<dyn Native>),
    Bridge(BridgeVideoDecoder),
}
pub(super) struct Software {
    inner: Inner,
    initialization: Option<Packet>,
    needs_initialization: bool,
}
impl Software {
    pub fn new(info: &StreamInfo) -> Result<Self> {
        let decoder: Box<dyn Native> = match &info.codec {
            Codec::Vp8 => Box::new(rpv_vp8::Decoder::new()),
            Codec::Mpeg1 | Codec::Mpeg2 => Box::new(rpv_mpeg2v::Decoder::new()),
            Codec::Mpeg4Asp => Box::new(rpv_mpeg4v::Decoder::new()),
            Codec::Theora => match rpv_theora::Decoder::new(&info.extradata) {
                Ok(d) => Box::new(d),
                Err(Error::Unsupported(_)) => return Self::bridge(info),
                Err(e) => return Err(e),
            },
            Codec::Vc1 => match rpv_vc1::Decoder::new(info) {
                Ok(d) => Box::new(d),
                Err(Error::Unsupported(_)) => return Self::bridge(info),
                Err(e) => return Err(e),
            },
            Codec::Other(name) if name == "wmv3" => match rpv_vc1::Decoder::new(info) {
                Ok(d) => Box::new(d),
                Err(Error::Unsupported(_)) => return Self::bridge(info),
                Err(e) => return Err(e),
            },
            Codec::ProRes => Box::new(rpv_prores::Decoder::new()),
            Codec::Vp9 => {
                let mut decoder = rpv_vp9sw::Decoder::new();
                decoder.set_threads(4);
                Box::new(decoder)
            }
            // Main/Main 10/RExt 8-12 bit; depth, chroma and capacity limits
            // surface as Unsupported while decoding and replay into the bridge.
            Codec::Hevc => match rpv_hevcsw::Decoder::with_threads(info, HEVC_THREADS) {
                Ok(d) => Box::new(d),
                Err(Error::Unsupported(_)) => return Self::bridge(info),
                Err(e) => return Err(e),
            },
            Codec::Other(name) if name == "dnxhd" => Box::new(rpv_dnxhd::Decoder::new()),
            Codec::Other(name) if matches!(name.as_str(), "h263" | "h263p") => {
                Box::new(rpv_mpeg4v::Decoder::new())
            }
            _ => return Self::bridge(info),
        };
        let initialization = (!info.extradata.is_empty()
            && matches!(info.codec, Codec::Mpeg1 | Codec::Mpeg2 | Codec::Mpeg4Asp))
        .then(|| Packet {
            stream: info.index,
            pts: None,
            dts: None,
            duration: None,
            keyframe: false,
            data: info.extradata.clone(),
        });
        Ok(Self {
            inner: Inner::Native(decoder),
            initialization,
            needs_initialization: true,
        })
    }
    pub fn bridge(info: &StreamInfo) -> Result<Self> {
        Ok(Self {
            inner: Inner::Bridge(BridgeVideoDecoder::new(info)?),
            initialization: None,
            needs_initialization: false,
        })
    }
    pub fn is_native(&self) -> bool {
        matches!(self.inner, Inner::Native(_))
    }
    pub fn send(&mut self, packet: &Packet) -> Result<()> {
        match &mut self.inner {
            Inner::Native(d) => {
                if self.needs_initialization {
                    if let Some(initialization) = &self.initialization {
                        d.send(initialization)?;
                    }
                    self.needs_initialization = false;
                }
                d.send(packet)
            }
            Inner::Bridge(d) => d.send(packet),
        }
    }
    pub fn receive(&mut self) -> Result<Option<VideoFrame>> {
        match &mut self.inner {
            Inner::Native(d) => d.receive(),
            Inner::Bridge(d) => d.receive(),
        }
    }
    pub fn finish(&mut self) -> Result<()> {
        match &mut self.inner {
            Inner::Native(d) => d.finish(),
            Inner::Bridge(d) => d.finish(),
        }
    }
    pub fn flush(&mut self) {
        match &mut self.inner {
            Inner::Native(d) => d.flush(),
            Inner::Bridge(d) => d.flush(),
        }
        self.needs_initialization = self.is_native();
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Decoder as Backend, Video, oracle};
    use super::*;
    enum Stage {
        Send,
        Receive,
        Finish,
    }
    struct FormatChange {
        inner: rpv_vp8::Decoder,
        stage: Stage,
        packets: usize,
        signaled: bool,
    }
    impl VideoDecoder for FormatChange {
        fn send(&mut self, packet: &Packet) -> Result<()> {
            self.packets += 1;
            if matches!(self.stage, Stage::Send) && self.packets == 3 {
                return Err(Error::Unsupported("test format change".into()));
            }
            self.inner.send(packet)
        }
        fn receive(&mut self) -> Result<Option<VideoFrame>> {
            if matches!(self.stage, Stage::Receive) && self.packets == 3 && !self.signaled {
                self.signaled = true;
                return Err(Error::Unsupported("test deferred format change".into()));
            }
            VideoDecoder::receive(&mut self.inner)
        }
        fn flush(&mut self) {
            self.inner.flush();
        }
    }
    impl Native for FormatChange {
        fn finish(&mut self) -> Result<()> {
            if matches!(self.stage, Stage::Finish) {
                return Err(Error::Unsupported("test EOF format change".into()));
            }
            Ok(())
        }
    }
    #[test]
    fn unsupported_send_receive_and_finish_replay_into_bridge_without_duplicates() {
        let (info, packets) = oracle::inputs(oracle::fixtures()[0]);
        let want = oracle::expected(&info, &packets);
        for stage in [Stage::Send, Stage::Receive, Stage::Finish] {
            let mut video = Video::new(&info, None).unwrap();
            video.inner = Backend::Cpu(Software {
                inner: Inner::Native(Box::new(FormatChange {
                    inner: rpv_vp8::Decoder::new(),
                    stage,
                    packets: 0,
                    signaled: false,
                })),
                initialization: None,
                needs_initialization: false,
            });
            let mut got = Vec::new();
            for packet in &packets {
                video.send(packet).unwrap();
                while let Some(frame) = video.receive().unwrap() {
                    let crate::playback::Frame::Cpu(frame) = frame else {
                        panic!()
                    };
                    got.push(oracle::record(frame));
                }
            }
            video.finish().unwrap();
            while let Some(frame) = video.receive().unwrap() {
                let crate::playback::Frame::Cpu(frame) = frame else {
                    panic!()
                };
                got.push(oracle::record(frame));
            }
            assert_eq!(video.backend(), "ffmpeg");
            assert_eq!(
                got.iter()
                    .map(|r| (&r.0, &r.1, &r.2, &r.3, &r.5))
                    .collect::<Vec<_>>(),
                want.iter()
                    .map(|r| (&r.0, &r.1, &r.2, &r.3, &r.5))
                    .collect::<Vec<_>>()
            );
        }
    }
}
