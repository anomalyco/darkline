//! Measurement units, drawing scales and the geometry behind PDF measurement marks.
//!
//! The scale of a page is the real-world length one point on the page stands for
//! (`Scale::units_per_pt`), read from an ISO 32000-1 `/VP` measurement viewport or set by hand.
//! Everything here is pure: parsing, formatting and plane geometry, with no PDF dependency.

use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_4};

/// A length, area or volume unit a scale and a measurement can be expressed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Unit {
    Pt,
    #[default]
    In,
    Ft,
    FtIn,
    Mm,
    Cm,
    M,
    Yd,
}

impl Unit {
    pub const ALL: [Unit; 8] = [Unit::Pt, Unit::In, Unit::Ft, Unit::FtIn, Unit::Mm, Unit::Cm, Unit::M, Unit::Yd];

    /// The short machine name (the CLI and stored settings use it).
    pub fn as_str(self) -> &'static str {
        match self {
            Unit::Pt => "pt",
            Unit::In => "in",
            Unit::Ft => "ft",
            Unit::FtIn => "ft-in",
            Unit::Mm => "mm",
            Unit::Cm => "cm",
            Unit::M => "m",
            Unit::Yd => "yd",
        }
    }

    /// Parse a unit, its plural or long name, or an area/volume spelling of it.
    pub fn parse(s: &str) -> Option<Unit> {
        let mut t = s.trim().to_lowercase();
        t = t
            .chars()
            .map(|c| match c {
                '\u{2018}' | '\u{2019}' | '\u{2032}' | '\u{00b4}' => '\'',
                '\u{201c}' | '\u{201d}' | '\u{2033}' | '\u{201f}' => '"',
                '\u{00b2}' => '2',
                '\u{00b3}' => '3',
                _ => c,
            })
            .collect();
        let t = t.trim().trim_end_matches('.').to_string();
        let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
        match t.as_str() {
            "pt" | "point" | "points" | "p" => Some(Unit::Pt),
            "in" | "inch" | "inches" | "\"" | "''" => Some(Unit::In),
            "ft" | "foot" | "feet" | "'" => Some(Unit::Ft),
            "ft-in" | "ftin" | "ft in" | "ft_in" | "ft-inch" | "ft-inches" | "feet-inch" | "feet-inches"
            | "feet inches" | "foot-inch" | "foot-inches" => Some(Unit::FtIn),
            "mm" | "millimeter" | "millimeters" | "millimetre" | "millimetres" => Some(Unit::Mm),
            "cm" | "centimeter" | "centimeters" | "centimetre" | "centimetres" => Some(Unit::Cm),
            "m" | "meter" | "meters" | "metre" | "metres" => Some(Unit::M),
            "yd" | "yds" | "yard" | "yards" => Some(Unit::Yd),
            "sq pt" | "sqpt" | "pt2" | "pt^2" | "square point" | "square points" => Some(Unit::Pt),
            "sq in" | "sqin" | "in2" | "in^2" | "square inch" | "square inches" => Some(Unit::In),
            "sq ft" | "sqft" | "ft2" | "ft^2" | "square foot" | "square feet" => Some(Unit::Ft),
            "sq mm" | "sqmm" | "mm2" | "mm^2" | "square millimeter" | "square millimeters" | "square millimetre" | "square millimetres" => Some(Unit::Mm),
            "sq cm" | "sqcm" | "cm2" | "cm^2" | "square centimeter" | "square centimeters" | "square centimetre" | "square centimetres" => Some(Unit::Cm),
            "sq m" | "sqm" | "m2" | "m^2" | "square meter" | "square meters" | "square metre" | "square metres" => Some(Unit::M),
            "sq yd" | "sqyd" | "yd2" | "yd^2" | "square yard" | "square yards" => Some(Unit::Yd),
            "cu pt" | "cupt" | "pt3" | "pt^3" | "cubic point" | "cubic points" => Some(Unit::Pt),
            "cu in" | "cuin" | "in3" | "in^3" | "cubic inch" | "cubic inches" => Some(Unit::In),
            "cu ft" | "cuft" | "ft3" | "ft^3" | "cubic foot" | "cubic feet" => Some(Unit::Ft),
            "cu mm" | "cumm" | "mm3" | "mm^3" | "cubic millimeter" | "cubic millimeters" | "cubic millimetre" | "cubic millimetres" => Some(Unit::Mm),
            "cu cm" | "cucm" | "cm3" | "cm^3" | "cubic centimeter" | "cubic centimeters" | "cubic centimetre" | "cubic centimetres" => Some(Unit::Cm),
            "cu m" | "cum" | "m3" | "m^3" | "cubic meter" | "cubic meters" | "cubic metre" | "cubic metres" => Some(Unit::M),
            "cu yd" | "cuyd" | "yd3" | "yd^3" | "cubic yard" | "cubic yards" => Some(Unit::Yd),
            _ => None,
        }
    }

    /// The unit label written in a PDF `/Measure` dictionary.
    pub fn pdf_label(self) -> &'static str {
        match self {
            Unit::Pt => "pt",
            Unit::In => "in",
            Unit::Ft => "ft",
            Unit::FtIn => "ft",
            Unit::Mm => "mm",
            Unit::Cm => "cm",
            Unit::M => "m",
            Unit::Yd => "yd",
        }
    }

    /// The area unit with a superscript exponent.
    pub fn area_symbol(self) -> &'static str {
        match self {
            Unit::Pt => "pt\u{00b2}",
            Unit::In => "in\u{00b2}",
            Unit::Ft => "ft\u{00b2}",
            Unit::FtIn => "ft\u{00b2}",
            Unit::Mm => "mm\u{00b2}",
            Unit::Cm => "cm\u{00b2}",
            Unit::M => "m\u{00b2}",
            Unit::Yd => "yd\u{00b2}",
        }
    }

    pub fn area_ascii(self) -> &'static str {
        match self {
            Unit::Pt => "pt^2",
            Unit::In => "in^2",
            Unit::Ft => "ft^2",
            Unit::FtIn => "ft^2",
            Unit::Mm => "mm^2",
            Unit::Cm => "cm^2",
            Unit::M => "m^2",
            Unit::Yd => "yd^2",
        }
    }

    /// The volume unit with a superscript exponent.
    pub fn volume_symbol(self) -> &'static str {
        match self {
            Unit::Pt => "pt\u{00b3}",
            Unit::In => "in\u{00b3}",
            Unit::Ft => "ft\u{00b3}",
            Unit::FtIn => "ft\u{00b3}",
            Unit::Mm => "mm\u{00b3}",
            Unit::Cm => "cm\u{00b3}",
            Unit::M => "m\u{00b3}",
            Unit::Yd => "yd\u{00b3}",
        }
    }

    pub fn volume_ascii(self) -> &'static str {
        match self {
            Unit::Pt => "pt^3",
            Unit::In => "in^3",
            Unit::Ft => "ft^3",
            Unit::FtIn => "ft^3",
            Unit::Mm => "mm^3",
            Unit::Cm => "cm^3",
            Unit::M => "m^3",
            Unit::Yd => "yd^3",
        }
    }

    /// Points in one unit of this kind (the inverse of the 1:1 paper-on-paper scale).
    pub fn points_per_unit(self) -> f64 {
        match self {
            Unit::Pt => 1.0,
            Unit::In => 72.0,
            Unit::Ft => 864.0,
            Unit::FtIn => 864.0,
            Unit::Yd => 2592.0,
            Unit::Mm => 72.0 / 25.4,
            Unit::Cm => 72.0 / 2.54,
            Unit::M => 72.0 / 0.0254,
        }
    }
}

/// A drawing scale: how many real-world units one PDF point (1/72 inch) stands for.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Scale {
    pub units_per_pt: f64,
    pub unit: Unit,
    #[cfg_attr(feature = "serde", serde(default))]
    pub ratio_label: String,
}

/// A named scale offered in the menus and accepted by `Scale::parse_ratio`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct Preset {
    pub id: &'static str,
    pub label: &'static str,
    pub ascii: &'static str,
    pub arch: bool,
    pub units_per_pt: f64,
    pub unit: Unit,
}

#[cfg(feature = "serde")]
impl<'de> serde::Deserialize<'de> for Preset {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        struct Raw {
            id: String,
        }
        let raw = <Raw as serde::Deserialize>::deserialize(deserializer)?;
        PRESETS
            .iter()
            .copied()
            .find(|p| p.id.eq_ignore_ascii_case(&raw.id))
            .ok_or_else(|| <D::Error as serde::de::Error>::custom("unknown scale preset"))
    }
}

/// The architectural scales (inches to a foot) and the metric ratios.
pub const PRESETS: &[Preset] = &[
    Preset { id: "arch-1-8", label: "1/8\u{2033} = 1\u{2032}-0\u{2033}", ascii: "1/8\" = 1'-0\"", arch: true, units_per_pt: 1.0 / 9.0, unit: Unit::FtIn },
    Preset { id: "arch-3-16", label: "3/16\u{2033} = 1\u{2032}-0\u{2033}", ascii: "3/16\" = 1'-0\"", arch: true, units_per_pt: 1.0 / 13.5, unit: Unit::FtIn },
    Preset { id: "arch-1-4", label: "1/4\u{2033} = 1\u{2032}-0\u{2033}", ascii: "1/4\" = 1'-0\"", arch: true, units_per_pt: 1.0 / 18.0, unit: Unit::FtIn },
    Preset { id: "arch-1-2", label: "1/2\u{2033} = 1\u{2032}-0\u{2033}", ascii: "1/2\" = 1'-0\"", arch: true, units_per_pt: 1.0 / 36.0, unit: Unit::FtIn },
    Preset { id: "arch-1", label: "1\u{2033} = 1\u{2032}-0\u{2033}", ascii: "1\" = 1'-0\"", arch: true, units_per_pt: 1.0 / 72.0, unit: Unit::FtIn },
    Preset { id: "metric-1-50", label: "1:50", ascii: "1:50", arch: false, units_per_pt: 50.0 * 0.0254 / 72.0, unit: Unit::M },
    Preset { id: "metric-1-100", label: "1:100", ascii: "1:100", arch: false, units_per_pt: 100.0 * 0.0254 / 72.0, unit: Unit::M },
    Preset { id: "metric-1-200", label: "1:200", ascii: "1:200", arch: false, units_per_pt: 200.0 * 0.0254 / 72.0, unit: Unit::M },
    Preset { id: "metric-1-500", label: "1:500", ascii: "1:500", arch: false, units_per_pt: 500.0 * 0.0254 / 72.0, unit: Unit::M },
];

fn normalize_quotes(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{2018}' | '\u{2019}' | '\u{2032}' | '\u{00b4}' => '\'',
            '\u{201c}' | '\u{201d}' | '\u{2033}' | '\u{201f}' => '"',
            _ => c,
        })
        .collect()
}

// Parse a scale from a ratio or preset: `1:100`, `1/4" = 1'-0"`, `1/4 in = 1 ft` or a preset id/label.
impl Scale {
    pub fn from_preset(p: &Preset) -> Scale {
        Scale { units_per_pt: p.units_per_pt, unit: p.unit, ratio_label: p.label.to_string() }
    }

    pub fn parse_ratio(spec: &str) -> Option<Scale> {
        let normalized = normalize_quotes(spec);
        let lower = normalized.trim().to_lowercase();
        let key = |s: &str| normalize_quotes(s).to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ");
        let want = key(&lower);
        if let Some(p) = PRESETS.iter().find(|p| key(p.id) == want || key(p.label) == want || key(p.ascii) == want) {
            return Some(Scale::from_preset(p));
        }
        if let Some((left, right)) = lower.split_once('=') {
            let (lin, _) = parse_ratio_side(left)?;
            let (rin, right_unit) = parse_ratio_side(right)?;
            if lin <= 0.0 || rin <= 0.0 || !lin.is_finite() || !rin.is_finite() {
                return None;
            }
            let unit = right_unit.unwrap_or(Unit::In);
            let real_value = rin / (unit.points_per_unit() / 72.0);
            let units_per_pt = real_value / (lin * 72.0);
            let scale = Scale { units_per_pt, unit, ratio_label: normalized.trim().to_string() };
            return scale.is_valid().then_some(scale);
        }
        if let Some((a, b)) = lower.split_once(':') {
            let a = parse_decimal(a)?;
            let b = parse_decimal(b)?;
            if a <= 0.0 || b <= 0.0 {
                return None;
            }
            let units_per_pt = (b / a) * 0.0254 / 72.0;
            let scale = Scale { units_per_pt, unit: Unit::M, ratio_label: normalized.trim().to_string() };
            return scale.is_valid().then_some(scale);
        }
        None
    }

    /// A scale from a measured paper distance in points and the real distance it stands for.
    pub fn from_calibration(pt_dist: f64, real_dist: f64, unit: Unit) -> Option<Scale> {
        if !pt_dist.is_finite() || !real_dist.is_finite() || pt_dist <= 0.0 || real_dist <= 0.0 {
            return None;
        }
        let units_per_pt = real_dist / pt_dist;
        if !units_per_pt.is_finite() || units_per_pt <= 0.0 {
            return None;
        }
        let ratio = units_per_pt * unit.points_per_unit();
        let ratio_label = if ratio.is_finite() && ratio > 0.0 { format!("1:{}", fixed_trimmed(ratio, 2)) } else { String::new() };
        Some(Scale { units_per_pt, unit, ratio_label })
    }

    /// A 1:1 scale: one point on the page is its physical size in `unit`.
    pub fn uncalibrated(unit: Unit) -> Scale {
        Scale { units_per_pt: 1.0 / unit.points_per_unit(), unit, ratio_label: "1:1".to_string() }
    }

    pub fn is_valid(&self) -> bool {
        self.units_per_pt.is_finite() && self.units_per_pt > 0.0
    }

    /// The named preset this scale matches, by physical ratio and unit family.
    pub fn matching_preset(&self) -> Option<&'static Preset> {
        if !self.is_valid() {
            return None;
        }
        let self_ratio = self.units_per_pt * self.unit.points_per_unit();
        if !self_ratio.is_finite() || self_ratio <= 0.0 {
            return None;
        }
        let family = |u: Unit| -> u8 {
            match u {
                Unit::Ft | Unit::FtIn => 1,
                Unit::Mm | Unit::Cm | Unit::M => 2,
                _ => 0,
            }
        };
        let self_family = family(self.unit);
        if self_family == 0 {
            return None;
        }
        let mut best: Option<(u8, &'static Preset)> = None;
        for p in PRESETS {
            if family(p.unit) != self_family {
                continue;
            }
            let p_ratio = p.units_per_pt * p.unit.points_per_unit();
            if !p_ratio.is_finite() || p_ratio <= 0.0 {
                continue;
            }
            if (self_ratio - p_ratio).abs() > p_ratio.abs() * 1e-4 {
                continue;
            }
            let rank = if self.unit == p.unit { 0 } else if self_family == 1 { 1 } else { 2 };
            if best.is_none_or(|(r, _)| rank < r) {
                best = Some((rank, p));
            }
        }
        best.map(|(_, p)| p)
    }

    /// The scale as shown in the interface: real prime and double-prime marks.
    pub fn display_label(&self) -> String {
        if let Some(p) = self.matching_preset() {
            return p.label.to_string();
        }
        let raw = if self.ratio_label.trim().is_empty() {
            let ratio = self.units_per_pt * self.unit.points_per_unit();
            if ratio.is_finite() && ratio > 0.0 { format!("1:{}", fixed_trimmed(ratio, 2)) } else { String::new() }
        } else {
            self.ratio_label.trim().to_string()
        };
        raw.replace('\'', "\u{2032}").replace('"', "\u{2033}")
    }

    pub fn length(&self, pts: f64) -> f64 {
        pts * self.units_per_pt
    }

    pub fn area(&self, pts_sq: f64) -> f64 {
        pts_sq * self.units_per_pt * self.units_per_pt
    }
}

fn parse_fraction(s: &str) -> Option<f64> {
    let t = s.trim();
    if let Some((a, b)) = t.split_once('/') {
        let a = parse_decimal(a)?;
        let b = parse_decimal(b)?;
        if b <= 0.0 {
            return None;
        }
        Some(a / b)
    } else {
        parse_decimal(t)
    }
}

fn parse_ratio_value(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if let Some((a, b)) = t.split_once(' ') {
        let a = parse_decimal(a)?;
        let b = parse_fraction(b)?;
        return Some(a + b);
    }
    if let Some((a, b)) = t.split_once('-')
        && !a.is_empty()
        && b.contains('/')
    {
        let a = parse_decimal(a)?;
        let b = parse_fraction(b)?;
        return Some(a + b);
    }
    parse_fraction(t)
}

/// One side of an equality ratio, as inches and the unit it was written in.
fn parse_ratio_side(s: &str) -> Option<(f64, Option<Unit>)> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    if let Some((feet_part, rest)) = t.split_once('\'') {
        let feet = parse_ratio_value(feet_part.trim())?;
        let rest = rest.trim().trim_start_matches('-').trim();
        let inches = if rest.is_empty() {
            0.0
        } else {
            let rest = rest.strip_suffix('"').unwrap_or(rest).trim();
            if rest.is_empty() { 0.0 } else { parse_ratio_value(rest)? }
        };
        return Some((feet * 12.0 + inches, Some(Unit::Ft)));
    }
    let split = t.char_indices().find(|(_, c)| c.is_alphabetic() || *c == '"' || *c == '\'').map(|(i, _)| i);
    let (number, unit_text) = match split {
        Some(i) => (&t[..i], t[i..].trim()),
        None => (t, ""),
    };
    let value = parse_ratio_value(number)?;
    let unit = if unit_text.is_empty() { None } else { Some(Unit::parse(unit_text)?) };
    let factor = match unit {
        Some(u) => u.points_per_unit() / 72.0,
        None => 1.0,
    };
    Some((value * factor, unit))
}

/// What a measurement is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum MeasureKind {
    #[default]
    Length,
    Perimeter,
    Area,
    Count,
}

impl MeasureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            MeasureKind::Length => "length",
            MeasureKind::Perimeter => "perimeter",
            MeasureKind::Area => "area",
            MeasureKind::Count => "count",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "length" | "len" => Some(MeasureKind::Length),
            "perimeter" | "perim" => Some(MeasureKind::Perimeter),
            "area" => Some(MeasureKind::Area),
            "count" | "counter" => Some(MeasureKind::Count),
            _ => None,
        }
    }
}

/// What a measurement annotation holds: its kind, scale, display unit and optional depth.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct MeasureData {
    #[cfg_attr(feature = "serde", serde(default))]
    pub kind: MeasureKind,
    #[cfg_attr(feature = "serde", serde(default))]
    pub scale: Option<Scale>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub unit: Unit,
    #[cfg_attr(feature = "serde", serde(default))]
    pub depth: Option<f64>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub label: Option<String>,
    #[cfg_attr(feature = "serde", serde(default))]
    pub count_index: Option<u32>,
}

/// Review state of a markup (the PDF annotation's review status).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum AnnotStatus {
    #[default]
    None,
    Accepted,
    Rejected,
    Completed,
    Cancelled,
}

impl AnnotStatus {
    pub const ALL: [AnnotStatus; 5] = [AnnotStatus::None, AnnotStatus::Accepted, AnnotStatus::Rejected, AnnotStatus::Completed, AnnotStatus::Cancelled];

    pub fn as_pdf_str(self) -> &'static str {
        match self {
            AnnotStatus::None => "None",
            AnnotStatus::Accepted => "Accepted",
            AnnotStatus::Rejected => "Rejected",
            AnnotStatus::Completed => "Completed",
            AnnotStatus::Cancelled => "Cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "none" => Some(AnnotStatus::None),
            "accepted" => Some(AnnotStatus::Accepted),
            "rejected" => Some(AnnotStatus::Rejected),
            "completed" => Some(AnnotStatus::Completed),
            "cancelled" | "canceled" => Some(AnnotStatus::Cancelled),
            _ => None,
        }
    }
}

/// Distance between two points in page space.
pub fn segment_length(a: [f64; 2], b: [f64; 2]) -> f64 {
    (b[0] - a[0]).hypot(b[1] - a[1])
}

/// Total length of a chain of segments.
pub fn polyline_length(pts: &[[f64; 2]]) -> f64 {
    pts.windows(2).map(|w| segment_length(w[0], w[1])).sum()
}

/// Distance around a closed polygon.
pub fn polygon_perimeter(pts: &[[f64; 2]]) -> f64 {
    if pts.len() < 2 {
        return 0.0;
    }
    pts.iter().zip(pts.iter().cycle().skip(1)).take(pts.len()).map(|(a, b)| segment_length(*a, *b)).sum()
}

/// Unsigned area of a closed polygon by the shoelace formula.
pub fn polygon_area(pts: &[[f64; 2]]) -> f64 {
    if pts.len() < 3 {
        return 0.0;
    }
    let mut sum = 0.0;
    for (a, b) in pts.iter().zip(pts.iter().cycle().skip(1)).take(pts.len()) {
        sum += a[0] * b[1] - b[0] * a[1];
    }
    if !sum.is_finite() {
        return 0.0;
    }
    sum.abs() * 0.5
}

/// Area centroid of a polygon, falling back to the vertex mean when the area is zero.
pub fn polygon_centroid(pts: &[[f64; 2]]) -> [f64; 2] {
    let mean = || {
        let mut n = 0usize;
        let (mut sx, mut sy) = (0.0, 0.0);
        for p in pts {
            if p[0].is_finite() && p[1].is_finite() {
                sx += p[0];
                sy += p[1];
                n += 1;
            }
        }
        if n == 0 || !sx.is_finite() || !sy.is_finite() {
            return [0.0, 0.0];
        }
        [sx / n as f64, sy / n as f64]
    };
    if pts.len() < 3 {
        return mean();
    }
    let mut a2 = 0.0;
    let mut cx = 0.0;
    let mut cy = 0.0;
    for (a, b) in pts.iter().zip(pts.iter().cycle().skip(1)).take(pts.len()) {
        let cross = a[0] * b[1] - b[0] * a[1];
        a2 += cross;
        cx += (a[0] + b[0]) * cross;
        cy += (a[1] + b[1]) * cross;
    }
    if !a2.is_finite() || a2.abs() < 1e-12 {
        return mean();
    }
    let (x, y) = (cx / (3.0 * a2), cy / (3.0 * a2));
    if x.is_finite() && y.is_finite() { [x, y] } else { mean() }
}

/// Snap the direction from `origin` to `pt` to the nearest multiple of 45 degrees.
pub fn snap_angle_45(origin: [f64; 2], pt: [f64; 2]) -> [f64; 2] {
    let dx = pt[0] - origin[0];
    let dy = pt[1] - origin[1];
    let len = dx.hypot(dy);
    if len == 0.0 {
        return origin;
    }
    let octant = ((dy.atan2(dx) / FRAC_PI_4).round() as i32).rem_euclid(8);
    let (ux, uy) = match octant {
        0 => (1.0, 0.0),
        1 => (FRAC_1_SQRT_2, FRAC_1_SQRT_2),
        2 => (0.0, 1.0),
        3 => (-FRAC_1_SQRT_2, FRAC_1_SQRT_2),
        4 => (-1.0, 0.0),
        5 => (-FRAC_1_SQRT_2, -FRAC_1_SQRT_2),
        6 => (0.0, -1.0),
        _ => (FRAC_1_SQRT_2, -FRAC_1_SQRT_2),
    };
    [origin[0] + ux * len, origin[1] + uy * len]
}

/// Parse a decimal number typed by a person: a decimal comma or dot, never NaN or infinity.
pub fn parse_decimal(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let normalized = if t.contains(',') && t.contains('.') {
        t.replace(',', "")
    } else {
        t.replace(',', ".")
    };
    normalized.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// Font size of a measurement label on a page of this size in points.
pub fn label_font_size(page_w: f64, page_h: f64) -> f64 {
    (page_w.min(page_h) / 80.0).clamp(9.0, 24.0)
}

fn fixed_trimmed(v: f64, decimals: usize) -> String {
    if !v.is_finite() {
        return v.to_string();
    }
    let v = if v == 0.0 { 0.0 } else { v };
    let s = format!("{v:.decimals$}");
    if s.contains('.') {
        let t = s.trim_end_matches('0').trim_end_matches('.');
        if t.is_empty() || t == "-0" { "0".to_string() } else { t.to_string() }
    } else if s == "-0" {
        "0".to_string()
    } else {
        s
    }
}

fn gcd(mut a: i64, mut b: i64) -> i64 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

fn format_ft_in(val: f64, ascii: bool) -> String {
    if !val.is_finite() {
        return val.to_string();
    }
    let (prime, dprime) = if ascii { ("'", "\"") } else { ("\u{2032}", "\u{2033}") };
    let neg = val < 0.0;
    let total = (val.abs() * 192.0).round() as i64;
    let feet = total / 192;
    let rem = total % 192;
    let inches = rem / 16;
    let frac = rem % 16;
    let sign = if neg && total > 0 { "-" } else { "" };
    let inch = if frac == 0 {
        format!("{inches}{dprime}")
    } else {
        let g = gcd(frac, 16);
        let n = frac / g;
        let d = 16 / g;
        if inches == 0 {
            format!("{n}/{d}{dprime}")
        } else {
            format!("{inches} {n}/{d}{dprime}")
        }
    };
    format!("{sign}{feet}{prime}-{inch}")
}

/// Format a length in `unit`; `FtIn` renders feet and inches rounded to the nearest 1/16 inch.
pub fn format_length(val: f64, unit: Unit, ascii: bool) -> String {
    if unit == Unit::FtIn {
        return format_ft_in(val, ascii);
    }
    format!("{} {}", fixed_trimmed(val, 2), unit.pdf_label())
}

/// Format an area in square `unit`.
pub fn format_area(val: f64, unit: Unit, ascii: bool) -> String {
    let suffix = if ascii { unit.area_ascii() } else { unit.area_symbol() };
    format!("{} {suffix}", fixed_trimmed(val, 2))
}

/// Format a volume in cubic `unit`.
pub fn format_volume(val: f64, unit: Unit, ascii: bool) -> String {
    let suffix = if ascii { unit.volume_ascii() } else { unit.volume_symbol() };
    format!("{} {suffix}", fixed_trimmed(val, 2))
}

/// A label in Windows-1252: prime marks become ASCII quotes, superscripts stay (0xB2/0xB3).
pub fn winansi_label(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\u{2032}' => '\'',
            '\u{2033}' => '"',
            _ => c,
        })
        .collect()
}

/// Wrap `s` in left-to-right isolate marks so a label keeps its order in right-to-left text.
pub fn ltr_isolate(s: &str) -> String {
    format!("\u{2066}{s}\u{2069}")
}
