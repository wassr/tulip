// SPDX-License-Identifier: GPL-3.0-or-later

//! Uxn virtual machine constants, opcode table, and mode-flag encoding.

/// Total addressable RAM in Uxn (64 KiB).
pub const RAM_SIZE: usize = 0x1_0000;

/// Start address of the zero page.
pub const ZP_START: u16 = 0x0000;

/// Inclusive end address of the zero page.
pub const ZP_END_INCLUSIVE: u16 = 0x00FF;

/// Address where `.rom` files are loaded (`vector reset`).
pub const ROM_BASE: u16 = 0x0100;

/// Maximum `.rom` file size in bytes (`0x10000 - 0x0100`).
pub const MAX_ROM_SIZE: usize = RAM_SIZE - ROM_BASE as usize;

/// Exclusive upper bound for the 256-byte device port space.
pub const DEVICE_SPACE_SIZE: u16 = 0x0100;

/// Mode bit for 16-bit short operations (`.2`).
pub const MODE_SHORT: u8 = 0x20;

/// Mode bit for return-stack operations (`.r`).
pub const MODE_RETURN: u8 = 0x40;

/// Mode bit for keep operations (`.k`).
pub const MODE_KEEP: u8 = 0x80;

/// Raw immediate opcode bytes (fixed upper bits over base `0x00`).
pub mod imm {
    pub const BRK: u8 = 0x00;
    pub const JCI: u8 = 0x20;
    pub const JMI: u8 = 0x40;
    pub const JSI: u8 = 0x60;
    pub const LIT: u8 = 0x80;
    pub const LIT2: u8 = 0xA0;
    pub const LITR: u8 = 0xC0;
    pub const LIT2R: u8 = 0xE0;
}

/// Combination of Uxn's `.2`, `.k`, and `.r` instruction mode flags.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Mode {
    pub short: bool,
    pub keep: bool,
    pub ret: bool,
}

impl Mode {
    pub const NONE: Self = Self {
        short: false,
        keep: false,
        ret: false,
    };

    pub const SHORT: Self = Self {
        short: true,
        keep: false,
        ret: false,
    };

    pub const KEEP: Self = Self {
        short: false,
        keep: true,
        ret: false,
    };

    pub const RET: Self = Self {
        short: false,
        keep: false,
        ret: true,
    };

    pub const fn bits(self) -> u8 {
        (if self.short { MODE_SHORT } else { 0 })
            | (if self.ret { MODE_RETURN } else { 0 })
            | (if self.keep { MODE_KEEP } else { 0 })
    }

    pub const fn is_empty(self) -> bool {
        !self.short && !self.keep && !self.ret
    }

    /// Parse canonical mode suffixes (`2`, `k`, `r`, `2k`, `2r`, `kr`, `2kr`).
    pub fn parse_canonical(s: &str) -> Option<Self> {
        match s {
            "2" => Some(Self {
                short: true,
                keep: false,
                ret: false,
            }),
            "k" => Some(Self {
                short: false,
                keep: true,
                ret: false,
            }),
            "r" => Some(Self {
                short: false,
                keep: false,
                ret: true,
            }),
            "2k" => Some(Self {
                short: true,
                keep: true,
                ret: false,
            }),
            "2r" => Some(Self {
                short: true,
                keep: false,
                ret: true,
            }),
            "kr" => Some(Self {
                short: false,
                keep: true,
                ret: true,
            }),
            "2kr" => Some(Self {
                short: true,
                keep: true,
                ret: true,
            }),
            _ => None,
        }
    }

    /// Canonical dot-suffix string (without leading dot), or empty string if none.
    pub const fn as_suffix(self) -> &'static str {
        match (self.short, self.keep, self.ret) {
            (false, false, false) => "",
            (true, false, false) => "2",
            (false, true, false) => "k",
            (false, false, true) => "r",
            (true, true, false) => "2k",
            (true, false, true) => "2r",
            (false, true, true) => "kr",
            (true, true, true) => "2kr",
        }
    }
}

/// All 32 base Uxn opcode mnemonics (values match their 5-bit base encoding `0x00..=0x1F`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Opcode {
    Brk = 0x00,
    Inc = 0x01,
    Pop = 0x02,
    Nip = 0x03,
    Swp = 0x04,
    Rot = 0x05,
    Dup = 0x06,
    Ovr = 0x07,
    Equ = 0x08,
    Neq = 0x09,
    Gth = 0x0A,
    Lth = 0x0B,
    Jmp = 0x0C,
    Jcn = 0x0D,
    Jsr = 0x0E,
    Sth = 0x0F,
    Ldz = 0x10,
    Stz = 0x11,
    Ldr = 0x12,
    Str = 0x13,
    Lda = 0x14,
    Sta = 0x15,
    Dei = 0x16,
    Deo = 0x17,
    Add = 0x18,
    Sub = 0x19,
    Mul = 0x1A,
    Div = 0x1B,
    And = 0x1C,
    Ora = 0x1D,
    Eor = 0x1E,
    Sft = 0x1F,
}

impl Opcode {
    /// Parse a lowercase Tulip mnemonic (excluding `lit`, `jci`, `jmi`, `jsi`).
    pub fn from_mnemonic(name: &str) -> Option<Self> {
        Some(match name {
            "brk" => Self::Brk,
            "inc" => Self::Inc,
            "pop" => Self::Pop,
            "nip" => Self::Nip,
            "swp" => Self::Swp,
            "rot" => Self::Rot,
            "dup" => Self::Dup,
            "ovr" => Self::Ovr,
            "equ" => Self::Equ,
            "neq" => Self::Neq,
            "gth" => Self::Gth,
            "lth" => Self::Lth,
            "jmp" => Self::Jmp,
            "jcn" => Self::Jcn,
            "jsr" => Self::Jsr,
            "sth" => Self::Sth,
            "ldz" => Self::Ldz,
            "stz" => Self::Stz,
            "ldr" => Self::Ldr,
            "str" => Self::Str,
            "lda" => Self::Lda,
            "sta" => Self::Sta,
            "dei" => Self::Dei,
            "deo" => Self::Deo,
            "add" => Self::Add,
            "sub" => Self::Sub,
            "mul" => Self::Mul,
            "div" => Self::Div,
            "and" => Self::And,
            "ora" => Self::Ora,
            "eor" => Self::Eor,
            "sft" => Self::Sft,
            _ => return None,
        })
    }

    /// Lowercase mnemonic string.
    pub const fn mnemonic(self) -> &'static str {
        match self {
            Self::Brk => "brk",
            Self::Inc => "inc",
            Self::Pop => "pop",
            Self::Nip => "nip",
            Self::Swp => "swp",
            Self::Rot => "rot",
            Self::Dup => "dup",
            Self::Ovr => "ovr",
            Self::Equ => "equ",
            Self::Neq => "neq",
            Self::Gth => "gth",
            Self::Lth => "lth",
            Self::Jmp => "jmp",
            Self::Jcn => "jcn",
            Self::Jsr => "jsr",
            Self::Sth => "sth",
            Self::Ldz => "ldz",
            Self::Stz => "stz",
            Self::Ldr => "ldr",
            Self::Str => "str",
            Self::Lda => "lda",
            Self::Sta => "sta",
            Self::Dei => "dei",
            Self::Deo => "deo",
            Self::Add => "add",
            Self::Sub => "sub",
            Self::Mul => "mul",
            Self::Div => "div",
            Self::And => "and",
            Self::Ora => "ora",
            Self::Eor => "eor",
            Self::Sft => "sft",
        }
    }

    /// Encode this opcode with mode flags. Returns `None` if `self == Opcode::Brk` and `mode` is non-empty.
    pub const fn encode(self, mode: Mode) -> Option<u8> {
        if matches!(self, Self::Brk) && !mode.is_empty() {
            return None;
        }
        Some((self as u8) | mode.bits())
    }

    /// Encode a `LIT` instruction with the given width and stack mode (keep bit is implicit).
    pub const fn encode_lit(short: bool, ret: bool) -> u8 {
        match (short, ret) {
            (false, false) => imm::LIT,
            (true, false) => imm::LIT2,
            (false, true) => imm::LITR,
            (true, true) => imm::LIT2R,
        }
    }

    /// Returns `true` if `name` is one of the 36 reserved lowercase Uxn mnemonics in spec §3.
    pub fn is_any_mnemonic(name: &str) -> bool {
        matches!(name, "lit" | "jci" | "jmi" | "jsi") || Self::from_mnemonic(name).is_some()
    }

    /// Format an opcode with its mode flags in Tulip syntax (e.g. `add.2`, `sth.2kr`).
    pub fn format_with_mode(self, mode: Mode) -> String {
        let suffix = mode.as_suffix();
        if suffix.is_empty() {
            self.mnemonic().to_string()
        } else {
            format!("{}.{suffix}", self.mnemonic())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_known_uxn_bytes() {
        assert_eq!(Opcode::Brk.encode(Mode::NONE), Some(0x00));
        assert_eq!(Opcode::Brk.encode(Mode::SHORT), None);
        assert_eq!(Opcode::Add.encode(Mode::SHORT), Some(0x38));
        assert_eq!(
            Opcode::Equ.encode(Mode {
                short: true,
                keep: true,
                ret: false
            }),
            Some(0xA8)
        );
        assert_eq!(
            Opcode::Sth.encode(Mode {
                short: true,
                keep: true,
                ret: true
            }),
            Some(0xEF)
        );
        assert_eq!(
            Opcode::Jmp.encode(Mode {
                short: true,
                keep: false,
                ret: true
            }),
            Some(0x6C)
        );
        assert_eq!(Opcode::Deo.encode(Mode::NONE), Some(0x17));
        assert_eq!(Opcode::Sft.encode(Mode::NONE), Some(0x1F));
    }

    #[test]
    fn encodes_lit_variants() {
        assert_eq!(Opcode::encode_lit(false, false), 0x80);
        assert_eq!(Opcode::encode_lit(true, false), 0xA0);
        assert_eq!(Opcode::encode_lit(false, true), 0xC0);
        assert_eq!(Opcode::encode_lit(true, true), 0xE0);
    }

    #[test]
    fn canonical_mode_roundtrip() {
        for s in ["2", "k", "r", "2k", "2r", "kr", "2kr"] {
            let mode = Mode::parse_canonical(s).unwrap();
            assert_eq!(mode.as_suffix(), s);
        }
        assert!(Mode::parse_canonical("r2").is_none());
        assert!(Mode::parse_canonical("k2").is_none());
    }

    #[test]
    fn mnemonic_table_is_complete() {
        for byte in 0..=0x1Fu8 {
            let op: Opcode = unsafe_free_lookup(byte);
            assert_eq!(Opcode::from_mnemonic(op.mnemonic()), Some(op));
            assert!(Opcode::is_any_mnemonic(op.mnemonic()));
        }
        for imm_name in ["lit", "jci", "jmi", "jsi"] {
            assert!(Opcode::is_any_mnemonic(imm_name));
            assert!(Opcode::from_mnemonic(imm_name).is_none());
        }
    }

    fn unsafe_free_lookup(byte: u8) -> Opcode {
        const ALL: [Opcode; 32] = [
            Opcode::Brk,
            Opcode::Inc,
            Opcode::Pop,
            Opcode::Nip,
            Opcode::Swp,
            Opcode::Rot,
            Opcode::Dup,
            Opcode::Ovr,
            Opcode::Equ,
            Opcode::Neq,
            Opcode::Gth,
            Opcode::Lth,
            Opcode::Jmp,
            Opcode::Jcn,
            Opcode::Jsr,
            Opcode::Sth,
            Opcode::Ldz,
            Opcode::Stz,
            Opcode::Ldr,
            Opcode::Str,
            Opcode::Lda,
            Opcode::Sta,
            Opcode::Dei,
            Opcode::Deo,
            Opcode::Add,
            Opcode::Sub,
            Opcode::Mul,
            Opcode::Div,
            Opcode::And,
            Opcode::Ora,
            Opcode::Eor,
            Opcode::Sft,
        ];
        ALL[byte as usize]
    }
}
