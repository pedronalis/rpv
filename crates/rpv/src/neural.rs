//! The neural restoration stage seen from the player: the `image-neural` key, the one pure
//! function that decides what runs, and where the network files live.
/// `image-neural=off|auto|anime|film`: `anime` and `film` force the content kind, `auto` takes it
/// from the background scan (not built yet, so `auto` still decides nothing).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NeuralKey {
    #[default]
    Off,
    Auto,
    Anime,
    Film,
}
impl NeuralKey {
    pub fn parse(text: &str) -> Option<NeuralKey> {
        match text.trim().to_ascii_lowercase().as_str() {
            "off" | "no" => Some(NeuralKey::Off),
            "auto" => Some(NeuralKey::Auto),
            "anime" => Some(NeuralKey::Anime),
            "film" => Some(NeuralKey::Film),
            _ => None,
        }
    }
    pub fn text(self) -> &'static str {
        match self {
            NeuralKey::Off => "off",
            NeuralKey::Auto => "auto",
            NeuralKey::Anime => "anime",
            NeuralKey::Film => "film",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Content {
    Anime,
    Film,
    #[default]
    Unknown,
}

/// What the stage does for a picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Choice {
    None,
    /// The 1x network inside the restore stage, with the weights of this content kind.
    Restore1x(Content),
    /// The 2x network as its own stage before the scaler (anime only).
    Upscale2x,
}

/// Which network files are present and listed (see [`Models`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Available {
    pub restore2x_anime: bool,
    pub restore1x_anime: bool,
    pub restore1x_film: bool,
}

/// Everything the decision looks at.
#[derive(Clone, Copy, Debug)]
pub struct Situation {
    pub key: NeuralKey,
    /// From the caller; only used under `auto`.
    pub detected: Content,
    /// Visible source and output size, width and height.
    pub source: [u32; 2],
    pub output: [u32; 2],
    pub hdr: bool,
    /// Compression strength of the file (0 for a remux).
    pub strength: f64,
    pub models: Available,
    /// The device has room for the network (`NN_BUDGET`).
    pub memory_ok: bool,
}

/// The 2x network serves sources up to this many lines.
pub const UPSCALE_MAX_LINES: u32 = 800;

pub fn decide(s: &Situation) -> Choice {
    let kind = match s.key {
        NeuralKey::Off => return Choice::None,
        NeuralKey::Auto => s.detected,
        NeuralKey::Anime => Content::Anime,
        NeuralKey::Film => Content::Film,
    };
    if s.hdr || !s.memory_ok || s.source.contains(&0) {
        return Choice::None;
    }
    let enlarged = (0..2).all(|i| u64::from(s.output[i]) * 2 >= u64::from(s.source[i]) * 3);
    match kind {
        Content::Anime if s.source[1] <= UPSCALE_MAX_LINES && enlarged => {
            if s.models.restore2x_anime {
                Choice::Upscale2x
            } else {
                Choice::None
            }
        }
        Content::Anime if s.models.restore1x_anime => Choice::Restore1x(Content::Anime),
        Content::Film if s.strength > 0.0 && s.models.restore1x_film => {
            Choice::Restore1x(Content::Film)
        }
        _ => Choice::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const ALL: Available = Available {
        restore2x_anime: true,
        restore1x_anime: true,
        restore1x_film: true,
    };
    fn situation(key: NeuralKey, detected: Content) -> Situation {
        Situation {
            key,
            detected,
            source: [1920, 1080],
            output: [1920, 1080],
            hdr: false,
            strength: 0.5,
            models: ALL,
            memory_ok: true,
        }
    }
    #[test]
    fn key_parses_the_four_words_and_nothing_else() {
        for (text, key) in [
            ("off", NeuralKey::Off),
            ("auto", NeuralKey::Auto),
            ("Anime", NeuralKey::Anime),
            (" film ", NeuralKey::Film),
        ] {
            assert_eq!(NeuralKey::parse(text), Some(key));
            assert_eq!(NeuralKey::parse(key.text()), Some(key));
        }
        assert_eq!(NeuralKey::parse("yes"), None);
        assert_eq!(NeuralKey::parse(""), None);
        assert_eq!(NeuralKey::default(), NeuralKey::Off);
    }
    #[test]
    fn decision_table() {
        let mut s = situation(NeuralKey::Anime, Content::Unknown);
        // 1x on anime at 1080p, whatever the compression.
        assert_eq!(decide(&s), Choice::Restore1x(Content::Anime));
        s.strength = 0.0;
        assert_eq!(decide(&s), Choice::Restore1x(Content::Anime));
        // 2x: 720p to 1440p, and the edges of the rule.
        let mut up = situation(NeuralKey::Anime, Content::Unknown);
        up.source = [1280, 720];
        up.output = [2560, 1440];
        assert_eq!(decide(&up), Choice::Upscale2x);
        up.output = [1920, 1080];
        assert_eq!(decide(&up), Choice::Upscale2x, "exactly 1.5x counts");
        up.output = [1919, 1080];
        assert_eq!(decide(&up), Choice::Restore1x(Content::Anime), "below 1.5x");
        up.output = [2560, 1079];
        assert_eq!(
            decide(&up),
            Choice::Restore1x(Content::Anime),
            "one axis short"
        );
        up.source = [1440, 800];
        up.output = [2880, 1600];
        assert_eq!(decide(&up), Choice::Upscale2x, "800 lines is the limit");
        up.source = [1442, 801];
        up.output = [2884, 1602];
        assert_eq!(decide(&up), Choice::Restore1x(Content::Anime), "801 lines");
        // Film: only with compression, never 2x.
        let mut f = situation(NeuralKey::Film, Content::Anime);
        assert_eq!(decide(&f), Choice::Restore1x(Content::Film));
        f.strength = 0.0;
        assert_eq!(decide(&f), Choice::None, "remux untouched");
        f.strength = 0.5;
        f.source = [1280, 720];
        f.output = [2560, 1440];
        assert_eq!(decide(&f), Choice::Restore1x(Content::Film));
        // HDR, memory and files.
        for mut x in [s, up, f] {
            x.hdr = true;
            assert_eq!(decide(&x), Choice::None);
        }
        s.hdr = false;
        s.memory_ok = false;
        assert_eq!(decide(&s), Choice::None);
        s.memory_ok = true;
        s.models.restore1x_anime = false;
        assert_eq!(decide(&s), Choice::None);
        let mut up = situation(NeuralKey::Anime, Content::Unknown);
        up.source = [1280, 720];
        up.output = [2560, 1440];
        up.models.restore2x_anime = false;
        assert_eq!(decide(&up), Choice::None);
        let mut f = situation(NeuralKey::Film, Content::Unknown);
        f.models.restore1x_film = false;
        assert_eq!(decide(&f), Choice::None);
        // Off decides nothing; auto waits for the detector.
        assert_eq!(
            decide(&situation(NeuralKey::Off, Content::Anime)),
            Choice::None
        );
        assert_eq!(
            decide(&situation(NeuralKey::Auto, Content::Unknown)),
            Choice::None
        );
        assert_eq!(
            decide(&situation(NeuralKey::Auto, Content::Anime)),
            Choice::Restore1x(Content::Anime)
        );
        assert_eq!(
            decide(&situation(NeuralKey::Auto, Content::Film)),
            Choice::Restore1x(Content::Film)
        );
    }
}
