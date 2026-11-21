//! Colours: the Paper Knot palette (see `styles/README.md`). Pine and warm paper for the ground,
//! rose for action and focus, and six quiet hues shared by methods, statuses and syntax.

use rune::{Color, oklch};
use rune_kit::syntax::{Highlight, Paint, Syntax, SyntaxTheme};

#[derive(Clone, Copy)]
pub struct Ui {
    pub dark: bool,
    /// The active request and response workspace.
    pub bg: Color,
    /// The response: a surface a step below the request.
    pub sunken: Color,
    /// Tab strip and status bar.
    pub chrome: Color,
    pub tab_active: Color,
    /// Inputs and code wells.
    pub field: Color,
    pub field_border: Color,
    pub seg_on: Color,
    pub popover: Color,
    pub line: Color,
    pub text: Color,
    pub muted: Color,
    pub faint: Color,
    pub hover: Color,
    /// Selected text.
    pub selection: Color,
    /// The highlighted row of a menu, palette or completion list.
    pub selected: Color,
    pub accent: Color,
    pub accent_hover: Color,
    pub on_accent: Color,
    /// Rain blue: GET, JSON keys, 3xx.
    pub blue: Color,
    /// Sage: POST, strings, 2xx.
    pub sage: Color,
    /// Honey: PUT, numbers, 4xx, warnings.
    pub honey: Color,
    /// Lilac: PATCH, WS, booleans and null.
    pub lilac: Color,
    /// Clay: DELETE, 5xx, errors.
    pub clay: Color,
    /// Sea glass: SSE, 1xx, live streams.
    pub sea: Color,
    pub success: Color,
    pub warning: Color,
    pub danger: Color,
    pub shadow: Color,
    pub scrim: Color,
    pub clear: Color,
}

/// An sRGB `0xRRGGBB` colour (Rune keeps colours linear).
fn hex(rgb: u32) -> Color {
    let c = |shift: u32| rune::color::srgb_decode(((rgb >> shift) & 0xff) as f32 / 255.0);
    Color { r: c(16), g: c(8), b: c(0), a: 1.0 }
}

impl Ui {
    pub fn new(dark: bool) -> Ui {
        let black = hex(0x000000);
        if dark {
            // The dark ground: one hue at low chroma, surfaces stepping up in lightness only, so
            // rose and the syntax hues carry the colour.
            let (hue, chroma) = (175.0, 0.016);
            let ground = |l: f32| oklch(l, chroma, hue);
            let (text, accent) = (oklch(0.945, 0.008, 70.0), hex(0xE9A0A8));
            let muted = oklch(0.74, chroma.min(0.014), hue);
            let (sage, honey, clay) = (hex(0xA9D4B2), hex(0xE7C58E), hex(0xF2A288));
            Ui {
                dark,
                bg: ground(0.212),
                sunken: ground(0.172),
                chrome: ground(0.16),
                tab_active: ground(0.265),
                field: ground(0.25),
                field_border: ground(0.32),
                seg_on: text.alpha(0.10),
                popover: ground(0.255),
                line: ground(0.29),
                text,
                muted,
                faint: oklch(0.58, chroma.min(0.014), hue),
                hover: text.alpha(0.06),
                selection: accent.alpha(0.24),
                selected: oklch(0.31, 0.028, 5.0),
                accent,
                accent_hover: hex(0xF2AFB7),
                on_accent: hex(0x24161B),
                blue: hex(0xA8C6E1),
                sage,
                honey,
                lilac: hex(0xCDBAF0),
                clay,
                sea: hex(0x9DCFC8),
                success: sage,
                warning: honey,
                danger: clay,
                shadow: black.alpha(0.5),
                scrim: black.alpha(0.3),
                clear: black.alpha(0.0),
            }
        } else {
            let (text, muted, accent) = (hex(0x182C23), hex(0x4E6257), hex(0x9C3956));
            let (sage, honey, clay) = (hex(0x28643E), hex(0x7A520F), hex(0x9A3C26));
            Ui {
                dark,
                bg: hex(0xFAF6EF),
                sunken: hex(0xF2EDE5),
                chrome: hex(0xEEE8E0),
                tab_active: hex(0xE5DED4),
                field: hex(0xE5DED4),
                field_border: hex(0xCEC5B9),
                seg_on: text.alpha(0.09),
                popover: hex(0xE5DED4),
                line: hex(0xCEC5B9),
                text,
                muted,
                faint: muted,
                hover: text.alpha(0.06),
                selection: accent.alpha(0.16),
                selected: hex(0xF3DDE1),
                accent,
                accent_hover: hex(0x862D47),
                on_accent: hex(0xFFF8F4),
                blue: hex(0x285B83),
                sage,
                honey,
                lilac: hex(0x644698),
                clay,
                sea: hex(0x24625C),
                success: sage,
                warning: honey,
                danger: clay,
                shadow: black.alpha(0.18),
                scrim: black.alpha(0.08),
                clear: black.alpha(0.0),
            }
        }
    }

    pub fn method(&self, method: &str) -> Color {
        match method {
            "GET" => self.blue,
            "POST" => self.sage,
            "PUT" => self.honey,
            "PATCH" | "WS" => self.lilac,
            "DELETE" => self.clay,
            "SSE" => self.sea,
            _ => self.muted,
        }
    }

    pub fn status(&self, code: u16) -> Color {
        match code {
            100..=199 => self.sea,
            200..=299 => self.sage,
            300..=399 => self.blue,
            400..=499 => self.honey,
            _ => self.clay,
        }
    }

    /// The palette's syntax roles: keys blue, strings sage, numbers honey, literals lilac.
    pub fn syntax(&self) -> SyntaxTheme {
        let quiet = self.muted;
        SyntaxTheme::neutral(self.dark)
            .with(Syntax::Property, self.blue)
            .with(Syntax::String, self.sage)
            .with(Syntax::Number, self.honey)
            .with(Syntax::Keyword, self.lilac)
            .with(Syntax::Type, self.sea)
            .with(Syntax::Function, self.blue)
            .with(Syntax::Regex, self.sea)
            .with(Syntax::Attribute, self.honey)
            .with(Syntax::Comment, quiet)
            .with(Syntax::Operator, quiet)
            .with(Syntax::Punctuation, self.text)
            .with(Syntax::Variable, self.text)
            .with(Syntax::Parameter, self.text)
            .with(Syntax::Inserted, self.sage)
            .with(Syntax::Deleted, self.clay)
    }
}

/// Highlight ranges with literals (`true`, `false`, `null`, `undefined`) told apart from numbers,
/// which the tokenizer gives one kind.
pub fn literals_apart(src: &str, ranges: &[Highlight]) -> Vec<Highlight> {
    ranges
        .iter()
        .map(|(r, p)| {
            let literal = matches!(p, Paint::Kind(Syntax::Number | Syntax::Keyword))
                && matches!(src.get(r.clone()).map(str::trim), Some("true" | "false" | "null" | "undefined"));
            if literal { (r.clone(), Paint::Kind(Syntax::Keyword)) } else { (r.clone(), *p) }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn literals_are_lilac_numbers_honey() {
        let ui = Ui::new(true);
        let src = "{ ok: true, n: null, x: 12 }";
        let ranges = rune_kit::syntax::highlight(Some("javascript"), src);
        let apart = literals_apart(src, &ranges);
        let kind = |word: &str| apart.iter().find(|(r, _)| src[r.clone()].trim() == word).map(|(_, p)| ui.syntax().paint(*p));
        assert_eq!(kind("true"), Some(ui.lilac));
        assert_eq!(kind("null"), Some(ui.lilac));
        assert_eq!(kind("12"), Some(ui.honey));
        assert_eq!(kind("ok"), Some(ui.blue));
    }
}
