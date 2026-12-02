/// Values from the Windows RegisterHotKey modifier flags.
const ALT: u32 = 0x0001;
const CTRL: u32 = 0x0002;
const SHIFT: u32 = 0x0004;
const WIN: u32 = 0x0008;
const NO_REPEAT: u32 = 0x4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hotkey {
    modifiers: u32,
    virtual_key: u8,
}

impl Hotkey {
    pub const DEFAULT: Self = Self {
        modifiers: CTRL | ALT | WIN,
        virtual_key: b'B',
    };
    pub const FALLBACK: Self = Self {
        modifiers: CTRL | ALT | SHIFT,
        virtual_key: b'B',
    };

    pub fn registration_flags(self) -> u32 {
        self.modifiers | NO_REPEAT
    }

    pub fn virtual_key(self) -> u32 {
        self.virtual_key.into()
    }
}

impl std::fmt::Display for Hotkey {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (flag, name) in [(CTRL, "ctrl"), (ALT, "alt"), (SHIFT, "shift"), (WIN, "win")] {
            if self.modifiers & flag != 0 {
                write!(formatter, "{name}+")?;
            }
        }
        match self.virtual_key {
            0x70..=0x7A => write!(formatter, "f{}", self.virtual_key - 0x6F),
            key => write!(formatter, "{}", char::from(key.to_ascii_lowercase())),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeySetting {
    Default,
    Off,
    Custom(Hotkey),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeyError {
    MissingKey,
    InvalidKey,
    ReservedKey,
    MultipleKeys,
    TooFewModifiers,
}

impl std::fmt::Display for HotkeyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::MissingKey => "hotkey needs a key",
            Self::InvalidKey => "hotkey key must be a letter, digit, or F1–F11",
            Self::ReservedKey => "Windows reserves F12",
            Self::MultipleKeys => "hotkey has more than one key",
            Self::TooFewModifiers => "hotkey needs two modifiers, including ctrl or win",
        })
    }
}

impl std::error::Error for HotkeyError {}

impl HotkeySetting {
    pub fn parse(value: Option<&str>, default_home: bool) -> Result<Self, HotkeyError> {
        let Some(value) = value else {
            return Ok(if default_home {
                Self::Default
            } else {
                Self::Off
            });
        };
        let value = value.trim().to_ascii_lowercase();
        match value.as_str() {
            "default" => return Ok(Self::Default),
            "off" | "none" => return Ok(Self::Off),
            _ => {}
        }
        let mut modifiers = 0u32;
        let mut key = None;
        for part in value.split('+').map(str::trim) {
            match part {
                "ctrl" => modifiers |= CTRL,
                "alt" => modifiers |= ALT,
                "shift" => modifiers |= SHIFT,
                "win" => modifiers |= WIN,
                "" => return Err(HotkeyError::MissingKey),
                _ if key.is_some() => return Err(HotkeyError::MultipleKeys),
                _ => key = Some(parse_key(part)?),
            }
        }
        let virtual_key = key.ok_or(HotkeyError::MissingKey)?;
        if modifiers.count_ones() < 2 || modifiers & (CTRL | WIN) == 0 {
            return Err(HotkeyError::TooFewModifiers);
        }
        Ok(Self::Custom(Hotkey {
            modifiers,
            virtual_key,
        }))
    }

    /// Try candidates in this order, stopping at the first successful registration.
    pub fn registration_candidates(self) -> impl Iterator<Item = Hotkey> {
        match self {
            Self::Default => [Some(Hotkey::DEFAULT), Some(Hotkey::FALLBACK)],
            Self::Off => [None, None],
            Self::Custom(hotkey) => [Some(hotkey), None],
        }
        .into_iter()
        .flatten()
    }
}

fn parse_key(part: &str) -> Result<u8, HotkeyError> {
    if let [key] = part.as_bytes()
        && key.is_ascii_alphanumeric()
    {
        return Ok(key.to_ascii_uppercase());
    }
    match part {
        "f1" => Ok(0x70),
        "f2" => Ok(0x71),
        "f3" => Ok(0x72),
        "f4" => Ok(0x73),
        "f5" => Ok(0x74),
        "f6" => Ok(0x75),
        "f7" => Ok(0x76),
        "f8" => Ok(0x77),
        "f9" => Ok(0x78),
        "f10" => Ok(0x79),
        "f11" => Ok(0x7A),
        "f12" => Err(HotkeyError::ReservedKey),
        _ => Err(HotkeyError::InvalidKey),
    }
}
