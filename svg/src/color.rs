//! CSS colours: `#rgb`, `#rgba`, `#rrggbb`, `#rrggbbaa`, `rgb()`/`rgba()`,
//! `hsl()`/`hsla()` (with commas or the newer spaces and slash), the named
//! colours, and `transparent`.

/// A colour, not premultiplied.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Color {
    pub const BLACK: Color = Color { r: 0, g: 0, b: 0, a: 255 };
    pub const TRANSPARENT: Color = Color { r: 0, g: 0, b: 0, a: 0 };

    pub const fn rgb(value: u32) -> Color {
        Color { r: (value >> 16) as u8, g: (value >> 8) as u8, b: value as u8, a: 255 }
    }
}

const NAMES: [(&str, u32); 148] = [
    ("aliceblue", 0xF0F8FF), ("antiquewhite", 0xFAEBD7), ("aqua", 0x00FFFF), ("aquamarine", 0x7FFFD4), ("azure", 0xF0FFFF),
    ("beige", 0xF5F5DC), ("bisque", 0xFFE4C4), ("black", 0x000000), ("blanchedalmond", 0xFFEBCD), ("blue", 0x0000FF),
    ("blueviolet", 0x8A2BE2), ("brown", 0xA52A2A), ("burlywood", 0xDEB887), ("cadetblue", 0x5F9EA0), ("chartreuse", 0x7FFF00),
    ("chocolate", 0xD2691E), ("coral", 0xFF7F50), ("cornflowerblue", 0x6495ED), ("cornsilk", 0xFFF8DC), ("crimson", 0xDC143C),
    ("cyan", 0x00FFFF), ("darkblue", 0x00008B), ("darkcyan", 0x008B8B), ("darkgoldenrod", 0xB8860B), ("darkgray", 0xA9A9A9),
    ("darkgreen", 0x006400), ("darkgrey", 0xA9A9A9), ("darkkhaki", 0xBDB76B), ("darkmagenta", 0x8B008B), ("darkolivegreen", 0x556B2F),
    ("darkorange", 0xFF8C00), ("darkorchid", 0x9932CC), ("darkred", 0x8B0000), ("darksalmon", 0xE9967A), ("darkseagreen", 0x8FBC8F),
    ("darkslateblue", 0x483D8B), ("darkslategray", 0x2F4F4F), ("darkslategrey", 0x2F4F4F), ("darkturquoise", 0x00CED1), ("darkviolet", 0x9400D3),
    ("deeppink", 0xFF1493), ("deepskyblue", 0x00BFFF), ("dimgray", 0x696969), ("dimgrey", 0x696969), ("dodgerblue", 0x1E90FF),
    ("firebrick", 0xB22222), ("floralwhite", 0xFFFAF0), ("forestgreen", 0x228B22), ("fuchsia", 0xFF00FF), ("gainsboro", 0xDCDCDC),
    ("ghostwhite", 0xF8F8FF), ("gold", 0xFFD700), ("goldenrod", 0xDAA520), ("gray", 0x808080), ("green", 0x008000),
    ("greenyellow", 0xADFF2F), ("grey", 0x808080), ("honeydew", 0xF0FFF0), ("hotpink", 0xFF69B4), ("indianred", 0xCD5C5C),
    ("indigo", 0x4B0082), ("ivory", 0xFFFFF0), ("khaki", 0xF0E68C), ("lavender", 0xE6E6FA), ("lavenderblush", 0xFFF0F5),
    ("lawngreen", 0x7CFC00), ("lemonchiffon", 0xFFFACD), ("lightblue", 0xADD8E6), ("lightcoral", 0xF08080), ("lightcyan", 0xE0FFFF),
    ("lightgoldenrodyellow", 0xFAFAD2), ("lightgray", 0xD3D3D3), ("lightgreen", 0x90EE90), ("lightgrey", 0xD3D3D3), ("lightpink", 0xFFB6C1),
    ("lightsalmon", 0xFFA07A), ("lightseagreen", 0x20B2AA), ("lightskyblue", 0x87CEFA), ("lightslategray", 0x778899), ("lightslategrey", 0x778899),
    ("lightsteelblue", 0xB0C4DE), ("lightyellow", 0xFFFFE0), ("lime", 0x00FF00), ("limegreen", 0x32CD32), ("linen", 0xFAF0E6),
    ("magenta", 0xFF00FF), ("maroon", 0x800000), ("mediumaquamarine", 0x66CDAA), ("mediumblue", 0x0000CD), ("mediumorchid", 0xBA55D3),
    ("mediumpurple", 0x9370DB), ("mediumseagreen", 0x3CB371), ("mediumslateblue", 0x7B68EE), ("mediumspringgreen", 0x00FA9A), ("mediumturquoise", 0x48D1CC),
    ("mediumvioletred", 0xC71585), ("midnightblue", 0x191970), ("mintcream", 0xF5FFFA), ("mistyrose", 0xFFE4E1), ("moccasin", 0xFFE4B5),
    ("navajowhite", 0xFFDEAD), ("navy", 0x000080), ("oldlace", 0xFDF5E6), ("olive", 0x808000), ("olivedrab", 0x6B8E23),
    ("orange", 0xFFA500), ("orangered", 0xFF4500), ("orchid", 0xDA70D6), ("palegoldenrod", 0xEEE8AA), ("palegreen", 0x98FB98),
    ("paleturquoise", 0xAFEEEE), ("palevioletred", 0xDB7093), ("papayawhip", 0xFFEFD5), ("peachpuff", 0xFFDAB9), ("peru", 0xCD853F),
    ("pink", 0xFFC0CB), ("plum", 0xDDA0DD), ("powderblue", 0xB0E0E6), ("purple", 0x800080), ("rebeccapurple", 0x663399),
    ("red", 0xFF0000), ("rosybrown", 0xBC8F8F), ("royalblue", 0x4169E1), ("saddlebrown", 0x8B4513), ("salmon", 0xFA8072),
    ("sandybrown", 0xF4A460), ("seagreen", 0x2E8B57), ("seashell", 0xFFF5EE), ("sienna", 0xA0522D), ("silver", 0xC0C0C0),
    ("skyblue", 0x87CEEB), ("slateblue", 0x6A5ACD), ("slategray", 0x708090), ("slategrey", 0x708090), ("snow", 0xFFFAFA),
    ("springgreen", 0x00FF7F), ("steelblue", 0x4682B4), ("tan", 0xD2B48C), ("teal", 0x008080), ("thistle", 0xD8BFD8),
    ("tomato", 0xFF6347), ("turquoise", 0x40E0D0), ("violet", 0xEE82EE), ("wheat", 0xF5DEB3), ("white", 0xFFFFFF),
    ("whitesmoke", 0xF5F5F5), ("yellow", 0xFFFF00), ("yellowgreen", 0x9ACD32),
];

fn hex(digit: u8) -> Option<u8> {
    (digit as char).to_digit(16).map(|d| d as u8)
}

/// A number, or a percentage of `full`.
fn component(text: &str, full: f32) -> Option<f32> {
    let text = text.trim();
    match text.strip_suffix('%') {
        Some(percent) => percent.trim().parse::<f32>().ok().map(|p| p / 100.0 * full),
        None => text.parse::<f32>().ok(),
    }
}

fn to_byte(value: f32) -> u8 {
    crate::math::round(value.clamp(0.0, 255.0)) as u8
}

fn hue_to_rgb(p: f32, q: f32, mut t: f32) -> f32 {
    if t < 0.0 {
        t += 1.0;
    }
    if t > 1.0 {
        t -= 1.0;
    }
    if t < 1.0 / 6.0 {
        p + (q - p) * 6.0 * t
    } else if t < 0.5 {
        q
    } else if t < 2.0 / 3.0 {
        p + (q - p) * (2.0 / 3.0 - t) * 6.0
    } else {
        p
    }
}

/// Parses a colour. `currentColor` and `none` are left to the caller.
pub fn parse(text: &str) -> Option<Color> {
    let text = text.trim();
    if let Some(digits) = text.strip_prefix('#') {
        let d: Option<alloc::vec::Vec<u8>> = digits.bytes().map(hex).collect();
        let d = d?;
        return match d.len() {
            3 | 4 => Some(Color { r: d[0] * 17, g: d[1] * 17, b: d[2] * 17, a: d.get(3).map_or(255, |a| a * 17) }),
            6 | 8 => Some(Color { r: d[0] << 4 | d[1], g: d[2] << 4 | d[3], b: d[4] << 4 | d[5], a: if d.len() == 8 { d[6] << 4 | d[7] } else { 255 } }),
            _ => None,
        };
    }
    let lower = text.to_ascii_lowercase();
    if let Some(open) = lower.find('(') {
        let function = lower[..open].trim();
        let body = lower[open + 1..].trim_end().strip_suffix(')')?;
        // Either "a, b, c, d" or "a b c / d".
        let (main, alpha) = match body.split_once('/') {
            Some((main, alpha)) => (main, Some(alpha)),
            None => (body, None),
        };
        let parts: alloc::vec::Vec<&str> = main.split(|c: char| c == ',' || c.is_whitespace()).filter(|p| !p.is_empty()).collect();
        let alpha = match (alpha, parts.get(3)) {
            (Some(a), _) => component(a, 1.0)?,
            (None, Some(a)) => component(a, 1.0)?,
            _ => 1.0,
        };
        if parts.len() < 3 {
            return None;
        }
        let a = to_byte(alpha * 255.0);
        return match function {
            "rgb" | "rgba" => Some(Color { r: to_byte(component(parts[0], 255.0)?), g: to_byte(component(parts[1], 255.0)?), b: to_byte(component(parts[2], 255.0)?), a }),
            "hsl" | "hsla" => {
                let hue = parts[0].trim_end_matches("deg").parse::<f32>().ok()? / 360.0;
                let hue = hue - crate::math::floor(hue);
                let saturation = component(parts[1], 1.0)?.clamp(0.0, 1.0);
                let lightness = component(parts[2], 1.0)?.clamp(0.0, 1.0);
                let q = if lightness < 0.5 { lightness * (1.0 + saturation) } else { lightness + saturation - lightness * saturation };
                let p = 2.0 * lightness - q;
                Some(Color {
                    r: to_byte(hue_to_rgb(p, q, hue + 1.0 / 3.0) * 255.0),
                    g: to_byte(hue_to_rgb(p, q, hue) * 255.0),
                    b: to_byte(hue_to_rgb(p, q, hue - 1.0 / 3.0) * 255.0),
                    a,
                })
            }
            _ => None,
        };
    }
    if lower == "transparent" {
        return Some(Color::TRANSPARENT);
    }
    NAMES.binary_search_by(|(name, _)| (*name).cmp(lower.as_str())).ok().map(|i| Color::rgb(NAMES[i].1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_colours() {
        assert!(NAMES.windows(2).all(|w| w[0].0 < w[1].0));
        assert_eq!(parse("#f80"), Some(Color { r: 255, g: 136, b: 0, a: 255 }));
        assert_eq!(parse("#FF880080"), Some(Color { r: 255, g: 136, b: 0, a: 128 }));
        assert_eq!(parse(" rgb(10, 20, 30) "), Some(Color { r: 10, g: 20, b: 30, a: 255 }));
        assert_eq!(parse("rgba(100%,0%,50%,.5)"), Some(Color { r: 255, g: 0, b: 128, a: 128 }));
        assert_eq!(parse("rgb(1 2 3 / 25%)"), Some(Color { r: 1, g: 2, b: 3, a: 64 }));
        assert_eq!(parse("hsl(120, 100%, 25%)"), Some(Color { r: 0, g: 128, b: 0, a: 255 }));
        assert_eq!(parse("RebeccaPurple"), Some(Color::rgb(0x663399)));
        assert_eq!(parse("transparent"), Some(Color::TRANSPARENT));
        assert_eq!(parse("#12"), None);
        assert_eq!(parse("nonsense"), None);
    }
}
