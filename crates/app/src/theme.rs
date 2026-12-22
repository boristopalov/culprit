use gpui::{Hsla, WindowAppearance, rgb};

#[derive(Clone, Copy)]
pub struct Theme {
    pub bg: Hsla,
    pub surface: Hsla,
    /// The selected tab.
    pub raised: Hsla,
    pub line: Hsla,
    pub hover: Hsla,
    pub selected: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    /// Bytes written.
    pub written: Hsla,
    /// Space taken.
    pub grew: Hsla,
    /// Space given back.
    pub shrank: Hsla,
    pub good: Hsla,
    pub warn: Hsla,
}

impl Theme {
    pub fn of(a: WindowAppearance) -> Self {
        let c = |v: u32| Hsla::from(rgb(v));
        match a {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self {
                bg: c(0x131314),
                surface: c(0x191919),
                raised: c(0x47474b),
                line: c(0x2b2b2d),
                hover: c(0x222224),
                selected: c(0x20334a),
                text: c(0xefefef),
                muted: c(0x9c9c9c),
                written: c(0x338ced),
                grew: c(0xe76624),
                shrank: c(0x00a888),
                good: c(0x0aac23),
                warn: c(0xfbb315),
            },
            _ => Self {
                bg: c(0xf6f6f7),
                surface: c(0xffffff),
                raised: c(0xffffff),
                line: c(0xe4e4e6),
                hover: c(0xf3f3f5),
                selected: c(0xdcebfc),
                text: c(0x191919),
                muted: c(0x666666),
                written: c(0x257de0),
                grew: c(0xf47230),
                shrank: c(0x00b894),
                good: c(0x0aac23),
                warn: c(0xfbb315),
            },
        }
    }
}
