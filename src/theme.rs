//! Theme tokens and appearance helpers from `docs/ui.md` (Tokyo Night).

use anomaly_rune_ui::DensityProfile;
use rune::Color;

use crate::model::ColorScheme;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeMode {
    Light,
    #[default]
    Dark,
    System,
}

impl ThemeMode {
    pub const ALL: [ThemeMode; 3] = [Self::Light, Self::Dark, Self::System];

    pub fn label(self) -> &'static str {
        match self {
            Self::Light => "浅色",
            Self::Dark => "深色",
            Self::System => "跟随系统",
        }
    }

    pub fn index(self) -> usize {
        match self {
            Self::Light => 0,
            Self::Dark => 1,
            Self::System => 2,
        }
    }

    pub fn from_index(i: usize) -> Self {
        Self::ALL.get(i).copied().unwrap_or(Self::Dark)
    }

    /// `None` lets `Paint::from_cx` follow the OS appearance (`cx.system_dark()`).
    pub fn dark_override(self) -> Option<bool> {
        match self {
            Self::Light => Some(false),
            Self::Dark => Some(true),
            Self::System => None,
        }
    }
}

/// Density mapping per ui.md §0: 紧凑/标准/宽松 -> Vault/Utility/Workspace.
/// The three labels come from ui.md; `DensityProfile` variants are `anomaly-rune-ui`'s names.
pub fn density_labels() -> [&'static str; 3] {
    ["紧凑", "标准", "宽松"]
}

pub fn density_index(profile: DensityProfile) -> usize {
    match profile {
        DensityProfile::Vault => 0,
        DensityProfile::Utility => 1,
        DensityProfile::Workspace => 2,
    }
}

pub fn density_from_index(index: usize) -> DensityProfile {
    match index {
        0 => DensityProfile::Vault,
        1 => DensityProfile::Utility,
        _ => DensityProfile::Workspace,
    }
}

/// Builds a linear-sRGB `Color` from a packed sRGB `0xRRGGBB` literal.
/// `rune::Color` channels are linear sRGB, so raw `byte / 255.0` is wrong here.
pub fn hex(rgb: u32) -> Color {
    Color::srgb(rgb)
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    pub bg: Color,
    pub bg_dark: Color,
    pub bg_panel: Color,
    pub bg_hover: Color,
    pub bg_active: Color,
    pub border: Color,
    pub text: Color,
    pub text_muted: Color,
    pub accent: Color,
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub cyan: Color,
    pub magenta: Color,
}

impl Palette {
    pub fn tokyo_night() -> Self {
        Self {
            dark: true,
            bg: hex(0x1a1b26),
            bg_dark: hex(0x16161e),
            bg_panel: hex(0x1f2335),
            bg_hover: hex(0x292e42),
            bg_active: hex(0x2f3549),
            border: hex(0x3b4261),
            text: hex(0xc0caf5),
            text_muted: hex(0x565f89),
            accent: hex(0x7aa2f7),
            success: hex(0x9ece6a),
            warning: hex(0xe0af68),
            error: hex(0xf7768e),
            cyan: hex(0x7dcfff),
            magenta: hex(0xbb9af7),
        }
    }

    pub fn tokyo_day() -> Self {
        Self {
            dark: false,
            bg: hex(0xe1e2e7),
            bg_dark: hex(0xd5d6db),
            bg_panel: hex(0xe9e9ed),
            bg_hover: hex(0xc4c8da),
            bg_active: hex(0xb6bad1),
            border: hex(0xb4b5c9),
            text: hex(0x343b58),
            text_muted: hex(0x848cb5),
            accent: hex(0x2e7de9),
            success: hex(0x587539),
            warning: hex(0x8c6c3e),
            error: hex(0xf52a65),
            cyan: hex(0x007197),
            magenta: hex(0x9854f1),
        }
    }

    pub fn solarized_dark() -> Self {
        Self {
            dark: true,
            bg: hex(0x002b36),
            bg_dark: hex(0x00222a),
            bg_panel: hex(0x073642),
            bg_hover: hex(0x586e75),
            bg_active: hex(0x657b83),
            border: hex(0x073642),
            text: hex(0x839496),
            text_muted: hex(0x586e75),
            accent: hex(0x268bd2),
            success: hex(0x859900),
            warning: hex(0xb58900),
            error: hex(0xdc322f),
            cyan: hex(0x2aa198),
            magenta: hex(0x6c71c4),
        }
    }

    pub fn resolve(mode: ThemeMode, scheme: ColorScheme, system_dark: bool) -> Self {
        let dark = match mode.dark_override() {
            Some(d) => d,
            None => system_dark,
        };
        match scheme {
            ColorScheme::TokyoNight => {
                if dark {
                    Self::tokyo_night()
                } else {
                    Self::tokyo_day()
                }
            }
            ColorScheme::TokyoDay => Self::tokyo_day(),
            ColorScheme::SolarizedDark => Self::solarized_dark(),
        }
    }
}

pub const MONO_STACK: &str =
    "JetBrains Mono, Fira Code, Cascadia Code, SF Mono, Menlo, Consolas, IBM Plex Mono, monospace";

pub const FONT_SIZE: f32 = 14.0;
pub const CELL_W: f32 = 8.4;
pub const CELL_H: f32 = 19.0;

pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let t = t.clamp(0.0, 1.0);
    Color {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
}
