//! Prefix-code tables. The tables are built once from the MPEG-1/2 code lists.

use crate::{bits::Bits, tables};

#[derive(Clone, Copy)]
struct Code {
    code: u16,
    len: u8,
    sym: i16,
}

pub struct Vlc {
    direct: Vec<(i16, u8)>,
    codes: Vec<Code>,
    max_len: u8,
}

impl Vlc {
    fn new(table: &[(u16, u8)], symbols: Option<&[i16]>) -> Self {
        let max_len = table.iter().map(|&(_, len)| len).max().unwrap_or(0);
        assert!(max_len <= 16);
        let mut direct = vec![(-1i16, 0u8); 1 << 16];
        let mut codes = Vec::with_capacity(table.len());
        for (i, &(code, len)) in table.iter().enumerate() {
            let sym = symbols.map_or(i as i16, |s| s[i]);
            codes.push(Code { code, len, sym });
            let shift = 16 - len as usize;
            let start = (code as usize) << shift;
            for slot in &mut direct[start..start + (1 << shift)] {
                *slot = (sym, len);
            }
        }
        Self {
            direct,
            codes,
            max_len,
        }
    }

    pub fn read(&self, bits: &mut Bits<'_>) -> Option<i16> {
        let (sym, len) = self.direct[bits.peek(16) as usize];
        if len != 0 && len as usize <= bits.bits_left() {
            bits.skip(len as usize)?;
            return Some(sym);
        }
        // Fewer than 16 bits left (end of stream): decode bit by bit.
        let mut code = 0u16;
        for len in 1..=self.max_len {
            code = (code << 1) | bits.read_bit()? as u16;
            if let Some(c) = self.codes.iter().find(|c| c.len == len && c.code == code) {
                return Some(c.sym);
            }
        }
        None
    }
}

macro_rules! table {
    ($name:ident, $table:expr, $symbols:expr) => {
        pub fn $name() -> &'static Vlc {
            static TABLE: std::sync::OnceLock<Vlc> = std::sync::OnceLock::new();
            TABLE.get_or_init(|| Vlc::new($table, $symbols))
        }
    };
}

table!(dc_luma, &tables::DC_LUMA, None);
table!(dc_chroma, &tables::DC_CHROMA, None);
table!(mb_incr, &tables::MB_INCR, None);
table!(mb_pattern, &tables::MB_PATTERN, None);
table!(motion, &tables::MOTION, None);
table!(mb_ptype, &tables::MB_PTYPE, None);
table!(mb_btype, &tables::MB_BTYPE, None);

const RL_SYMBOLS: [i16; 113] = {
    let mut symbols = [0i16; 113];
    let mut i = 0;
    while i < 113 {
        symbols[i] = i as i16;
        i += 1;
    }
    symbols
};

pub fn rl_mpeg1() -> &'static Vlc {
    static TABLE: std::sync::OnceLock<Vlc> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| Vlc::new(&tables::RL_MPEG1, Some(&RL_SYMBOLS)))
}

pub fn rl_mpeg2() -> &'static Vlc {
    static TABLE: std::sync::OnceLock<Vlc> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| Vlc::new(&tables::RL_MPEG2, Some(&RL_SYMBOLS)))
}
