//! Custom auto-optimize rules for imported images (`autoOptimizeRules` setting, a JSON list).
//!
//! A rule is a condition (width / height / area / file size / format) plus an action (downscale, convert,
//! leave as is). The first matching rule wins. An empty or unreadable list means the four classic
//! `autoOptimize*` settings apply unchanged.

use serde::{Deserialize, Serialize};

/// Settings key holding the JSON rule list.
pub const KEY: &str = "autoOptimizeRules";
/// Most rules kept; extra entries in a stored list are ignored.
pub const MAX_RULES: usize = 24;

/// What a rule looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Field {
    /// Width in pixels.
    Width,
    /// Height in pixels.
    Height,
    /// Width x height in megapixels.
    Area,
    /// Source file size in MB.
    Size,
    /// Source format.
    Format,
}

/// How the condition compares.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    /// Greater than.
    Gt,
    /// Less than.
    Lt,
    /// Equal.
    Eq,
    /// Format is.
    Is,
    /// Format is not.
    IsNot,
}

/// What a matching rule does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Act {
    /// Scale down so the longest side is at most `px`.
    Downscale,
    /// Re-encode as `format` (`jpg` / `png`) at `quality`.
    Convert,
    /// Leave the image as it is.
    Keep,
}

/// One rule. Flat on purpose: the settings editor changes one field at a time.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rule {
    /// Condition subject.
    pub field: Field,
    /// Comparison.
    pub op: Op,
    /// Threshold: a number for width / height / area / size, a format name (`png`, `jpg`, …) for format.
    pub value: String,
    /// Action.
    pub action: Act,
    /// Longest side for [`Act::Downscale`].
    pub px: u32,
    /// Target format for [`Act::Convert`]: `jpg` or `png`.
    pub format: String,
    /// JPEG quality for [`Act::Convert`], `50..=100`.
    pub quality: u8,
}

impl Default for Rule {
    fn default() -> Self {
        Self {
            field: Field::Width,
            op: Op::Gt,
            value: "4096".into(),
            action: Act::Downscale,
            px: 4096,
            format: "jpg".into(),
            quality: 90,
        }
    }
}

/// What an image looks like to the conditions.
#[derive(Clone, Debug)]
pub struct Facts {
    /// Pixel width.
    pub width: f64,
    /// Pixel height.
    pub height: f64,
    /// File size in bytes.
    pub bytes: usize,
    /// Lower-case format name: `png`, `jpg`, `webp`, `gif`, `bmp`, …
    pub format: String,
}

/// The effective result of a matching rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Do nothing.
    Keep,
    /// Longest side limit.
    Downscale(u32),
    /// Convert to JPG (`true`) or PNG (`false`) at this quality.
    Convert(bool, u8),
}

/// Normalise a format word (`jpeg` -> `jpg`, case folded).
pub fn norm_format(s: &str) -> String {
    let s = s.trim().trim_start_matches('.').to_ascii_lowercase();
    if s == "jpeg" { "jpg".into() } else { s }
}

impl Rule {
    /// Whether the condition holds. A threshold that does not parse never matches.
    pub fn matches(&self, f: &Facts) -> bool {
        let (actual, text) = match self.field {
            Field::Width => (f.width, false),
            Field::Height => (f.height, false),
            Field::Area => (f.width * f.height / 1_000_000.0, false),
            Field::Size => (f.bytes as f64 / 1_000_000.0, false),
            Field::Format => (0.0, true),
        };
        if text {
            let same = norm_format(&self.value) == norm_format(&f.format);
            return match self.op {
                Op::Is | Op::Eq => same,
                Op::IsNot => !same,
                _ => false,
            };
        }
        let Ok(limit) = self.value.trim().parse::<f64>() else { return false };
        match self.op {
            Op::Gt => actual > limit,
            Op::Lt => actual < limit,
            Op::Eq => (actual - limit).abs() < 1e-9,
            Op::Is | Op::IsNot => false,
        }
    }

    /// What the rule does to a match.
    pub fn outcome(&self) -> Outcome {
        match self.action {
            Act::Keep => Outcome::Keep,
            Act::Downscale => Outcome::Downscale(self.px.clamp(16, 16384)),
            Act::Convert => Outcome::Convert(norm_format(&self.format) != "png", self.quality.clamp(50, 100)),
        }
    }
}

/// Parse the stored JSON. Anything unreadable gives an empty list (= the classic settings).
pub fn parse(json: &str) -> Vec<Rule> {
    if json.trim().is_empty() {
        return Vec::new();
    }
    let mut rules: Vec<Rule> = serde_json::from_str(json).unwrap_or_default();
    rules.truncate(MAX_RULES);
    rules
}

/// The rule list as stored.
pub fn to_json(rules: &[Rule]) -> String {
    if rules.is_empty() { String::new() } else { serde_json::to_string(rules).unwrap_or_default() }
}

/// First rule that matches decides.
pub fn first_match(rules: &[Rule], facts: &Facts) -> Option<Outcome> {
    rules.iter().find(|r| r.matches(facts)).map(Rule::outcome)
}

/// Read the rules from the settings store.
pub fn load(core: &crate::Core) -> Vec<Rule> {
    match core.settings.get(KEY) {
        Some(crate::settings::Value::Text(json)) => parse(json),
        _ => Vec::new(),
    }
}

/// A rule edit from the settings panel: `field`, `op`, `value`, `action`, `px`, `format`, `quality`.
pub fn edit(rule: &mut Rule, what: &str, text: &str) {
    match what {
        "field" => {
            rule.field = match text {
                "height" => Field::Height,
                "area" => Field::Area,
                "size" => Field::Size,
                "format" => Field::Format,
                _ => Field::Width,
            };
            // Keep op and value valid for the new subject.
            if rule.field == Field::Format {
                rule.op = Op::Is;
                rule.value = "png".into();
            } else {
                if matches!(rule.op, Op::Is | Op::IsNot) {
                    rule.op = Op::Gt;
                }
                if rule.value.parse::<f64>().is_err() {
                    rule.value = match rule.field {
                        Field::Area => "12",
                        Field::Size => "5",
                        _ => "4096",
                    }
                    .into();
                }
            }
        }
        "op" => {
            rule.op = match text {
                "lt" => Op::Lt,
                "eq" => Op::Eq,
                "is" => Op::Is,
                "isnot" => Op::IsNot,
                _ => Op::Gt,
            }
        }
        "value" => rule.value = text.trim().chars().take(16).collect(),
        "action" => {
            rule.action = match text {
                "convert" => Act::Convert,
                "keep" => Act::Keep,
                _ => Act::Downscale,
            }
        }
        "px" => {
            if let Ok(n) = text.trim().parse::<u32>() {
                rule.px = n.clamp(16, 16384);
            }
        }
        "format" => rule.format = if text == "png" { "png".into() } else { "jpg".into() },
        "quality" => {
            if let Ok(n) = text.trim().parse::<u8>() {
                rule.quality = n.clamp(50, 100);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(w: f64, h: f64, bytes: usize, format: &str) -> Facts {
        Facts { width: w, height: h, bytes, format: format.into() }
    }
    fn rule(field: Field, op: Op, value: &str, action: Act) -> Rule {
        Rule { field, op, value: value.into(), action, ..Rule::default() }
    }

    #[test]
    fn each_condition_and_first_match() {
        let f = facts(5000.0, 2000.0, 5_100_000, "png");
        assert!(rule(Field::Width, Op::Gt, "4096", Act::Keep).matches(&f));
        assert!(!rule(Field::Height, Op::Gt, "4096", Act::Keep).matches(&f));
        assert!(rule(Field::Height, Op::Lt, "2001", Act::Keep).matches(&f));
        assert!(rule(Field::Area, Op::Gt, "9.9", Act::Keep).matches(&f));
        // 5,100,000 bytes is > 5 decimal MB (5,000,000) even though it is < 5 MiB (5,242,880).
        assert!(rule(Field::Size, Op::Gt, "5", Act::Keep).matches(&f));
        assert!(!rule(Field::Size, Op::Gt, "5", Act::Keep).matches(&facts(5000.0, 2000.0, 5_000_000, "png")));
        assert!(rule(Field::Size, Op::Eq, "5", Act::Keep).matches(&facts(5000.0, 2000.0, 5_000_000, "png")));
        assert!(rule(Field::Width, Op::Eq, "5000", Act::Keep).matches(&f));
        assert!(rule(Field::Format, Op::Is, "PNG", Act::Keep).matches(&f));
        assert!(rule(Field::Format, Op::IsNot, "jpeg", Act::Keep).matches(&f));
        assert!(!rule(Field::Width, Op::Gt, "abc", Act::Keep).matches(&f), "bad threshold never matches");
        let rules = vec![
            rule(Field::Format, Op::Is, "jpg", Act::Keep),
            rule(Field::Width, Op::Gt, "4096", Act::Downscale),
            rule(Field::Width, Op::Gt, "100", Act::Convert),
        ];
        assert_eq!(first_match(&rules, &f), Some(Outcome::Downscale(4096)));
        assert_eq!(first_match(&rules, &facts(200.0, 100.0, 10, "png")), Some(Outcome::Convert(true, 90)));
        assert_eq!(first_match(&rules, &facts(50.0, 50.0, 10, "png")), None);
    }

    #[test]
    fn bad_json_is_ignored_and_round_trips() {
        assert!(parse("").is_empty());
        assert!(parse("{not json").is_empty());
        assert!(parse("[{\"field\":\"nope\"}]").is_empty());
        let rules = vec![Rule::default(), rule(Field::Format, Op::Is, "gif", Act::Keep)];
        assert_eq!(parse(&to_json(&rules)), rules);
        assert_eq!(to_json(&[]), "");
    }
}
