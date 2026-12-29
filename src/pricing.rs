//! Versioned USD list rates per million text tokens, model normalization,
//! and optional user overrides (`<state_dir>/pricing-overrides.json`).

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

pub const PRICE_CHECKED_AT: &str = "2026-12-29";

pub const OPENAI_PRICING_URL: &str = "https://developers.openai.com/api/docs/pricing";
pub const GOOGLE_PRICING_URL: &str = "https://ai.google.dev/gemini-api/docs/pricing";
pub const ANTHROPIC_PRICING_URL: &str = "https://platform.claude.com/docs/en/about-claude/pricing";

pub type Rates = [Option<f64>; 4]; // [fresh_input, cache_read, cache_write, output]

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub model: Option<String>,
    pub rates: Rates,
    pub threshold: Option<u64>,
    pub long_context: bool,
    pub effective_from: Option<String>,
    pub effective_before: Option<String>,
}

impl Price {
    pub fn unpriced() -> Self {
        Self {
            model: None,
            rates: [None, None, None, None],
            threshold: None,
            long_context: false,
            effective_from: None,
            effective_before: None,
        }
    }

    pub fn estimate(&self, amounts: [u64; 4]) -> (f64, u64) {
        let mut cost = 0.0;
        let mut unpriced = 0u64;
        for (amount, rate) in amounts.into_iter().zip(self.rates.into_iter()) {
            if let Some(r) = rate {
                cost += (amount as f64) * r;
            } else {
                unpriced += amount;
            }
        }
        (cost / 1_000_000.0, unpriced)
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PricingOverrideEntry {
    pub rates: Rates,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_threshold: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_rates: Option<Rates>,
}

pub fn valid_rates(rates: &Rates) -> bool {
    rates.iter().any(|r| r.is_some())
        && rates
            .iter()
            .all(|r| r.map(|v| v.is_finite() && (0.0..=1_000_000.0).contains(&v)).unwrap_or(true))
}

#[derive(Debug, Clone, Default)]
pub struct PricingOverrides {
    entries: HashMap<String, PricingOverrideEntry>,
}

impl PricingOverrides {
    pub fn load(state_dir: &Path) -> Self {
        let path = state_dir.join("pricing-overrides.json");
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let Ok(parsed) = serde_json::from_str::<HashMap<String, PricingOverrideEntry>>(&raw) else {
            return Self::default();
        };
        let entries = parsed
            .into_iter()
            .filter(|(k, v)| !k.trim().is_empty() && valid_rates(&v.rates))
            .map(|(k, v)| (base_model(&k), v))
            .collect();
        Self { entries }
    }

    pub fn entries(&self) -> &HashMap<String, PricingOverrideEntry> {
        &self.entries
    }

    pub fn set(&mut self, model: &str, rates: Option<Rates>) -> Result<(), &'static str> {
        let key = base_model(model);
        if key.is_empty() || key.len() > 100 {
            return Err("invalid model name");
        }
        match rates {
            None => {
                self.entries.remove(&key);
            }
            Some(r) => {
                if !valid_rates(&r) {
                    return Err("invalid rates");
                }
                self.entries.insert(
                    key,
                    PricingOverrideEntry {
                        rates: r,
                        long_threshold: None,
                        long_rates: None,
                    },
                );
            }
        }
        Ok(())
    }

    pub fn save(&self, state_dir: &Path) -> std::io::Result<()> {
        let target = state_dir.join("pricing-overrides.json");
        let tmp = state_dir.join("pricing-overrides.tmp");
        let mut sorted: std::collections::BTreeMap<&String, &PricingOverrideEntry> =
            std::collections::BTreeMap::new();
        for (k, v) in &self.entries {
            sorted.insert(k, v);
        }
        let body = serde_json::to_vec_pretty(&sorted)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(&tmp, body)?;
        std::fs::rename(&tmp, &target)
    }
}

pub fn price_sources() -> serde_json::Value {
    serde_json::json!({
        "openai": OPENAI_PRICING_URL,
        "google": GOOGLE_PRICING_URL,
        "anthropic": ANTHROPIC_PRICING_URL,
    })
}

fn builtin_rate(model: &str) -> Option<Rates> {
    let r = match model {
        // OpenAI
        "gpt-6.3-astra" | "gpt-6.2-astra" => [Some(8.0), Some(0.4), Some(10.0), Some(40.0)],
        "gpt-6.2-sol" | "gpt-6.1-sol" => [Some(2.0), Some(0.1), Some(2.5), Some(10.0)],
        "gpt-6.1-terra" => [Some(1.0), Some(0.05), Some(1.25), Some(5.0)],
        "gpt-6-astra" => [Some(10.0), Some(1.0), Some(12.5), Some(50.0)],
        "gpt-6-sol" => [Some(2.0), Some(0.2), Some(2.5), Some(10.0)],
        "gpt-6-luna" => [Some(0.1), Some(0.01), Some(0.125), Some(0.5)],
        "gpt-5.6-sol" => [Some(4.0), Some(0.4), Some(5.0), Some(20.0)],
        "gpt-5.6-terra" => [Some(2.0), Some(0.2), Some(2.5), Some(12.0)],
        "gpt-5.6-luna" => [Some(0.2), Some(0.02), Some(0.25), Some(1.2)],
        "gpt-5.5" => [Some(5.0), Some(0.5), None, Some(30.0)],
        "gpt-5.5-pro" => [Some(30.0), None, None, Some(180.0)],
        "gpt-5.4" => [Some(2.5), Some(0.25), None, Some(15.0)],
        "gpt-5.4-mini" => [Some(0.75), Some(0.075), None, Some(4.5)],
        "gpt-5.4-nano" => [Some(0.2), Some(0.02), None, Some(1.25)],
        "gpt-5.3-codex" | "gpt-5.2-codex" | "gpt-5.2" => [Some(1.75), Some(0.175), None, Some(14.0)],
        "gpt-5.1-codex" | "gpt-5.1" | "gpt-5" => [Some(1.25), Some(0.125), None, Some(10.0)],
        "gpt-5-mini" => [Some(0.25), Some(0.025), None, Some(2.0)],
        "gpt-5-nano" => [Some(0.05), Some(0.005), None, Some(0.4)],

        // Google Gemini
        "gemini-4-neon" => [Some(3.0), Some(0.15), None, Some(15.0)],
        "gemini-4-helium" | "gemini-4-hydrogen" => [Some(1.5), Some(0.075), None, Some(7.5)],
        "gemini-3.7-flash" | "gemini-3.6-flash" => [Some(1.5), Some(0.15), None, Some(7.5)],
        "gemini-3.1-pro" | "gemini-3-pro" => [Some(2.0), Some(0.2), None, Some(12.0)],
        "gemini-3-flash-preview" => [Some(0.5), Some(0.05), None, Some(3.0)],
        "gemini-3.1-flash-lite" => [Some(0.25), Some(0.025), None, Some(1.5)],
        "gemini-2.5-pro" => [Some(1.25), Some(0.125), None, Some(10.0)],
        "gemini-2.5-flash" => [Some(0.3), Some(0.03), None, Some(2.5)],
        "gemini-2.5-flash-lite" => [Some(0.1), Some(0.01), None, Some(0.4)],

        // Anthropic Claude
        "claude-fable-5-2" => [Some(8.0), Some(0.2), Some(10.0), Some(40.0)],
        "claude-fable-5-1" => [Some(10.0), Some(0.25), Some(12.5), Some(50.0)],
        "claude-opus-5-5" => [Some(4.0), Some(0.2), Some(5.0), Some(20.0)],
        "claude-sonnet-5-5" => [Some(2.0), Some(0.1), Some(2.5), Some(10.0)],
        "claude-opus-4-6" | "claude-opus-4-5" => [Some(5.0), Some(0.5), Some(6.25), Some(25.0)],
        "claude-sonnet-4-6" | "claude-sonnet-4-5" | "claude-sonnet-4" => {
            [Some(3.0), Some(0.3), Some(3.75), Some(15.0)]
        }
        "claude-opus-4" => [Some(15.0), Some(1.5), Some(18.75), Some(75.0)],
        "claude-haiku-4-5" => [Some(1.0), Some(0.1), Some(1.25), Some(5.0)],

        _ => return None,
    };
    Some(r)
}

fn is_openai_long(model: &str) -> bool {
    matches!(
        model,
        "gpt-6.3-astra"
            | "gpt-6.2-astra"
            | "gpt-6.2-sol"
            | "gpt-6.1-sol"
            | "gpt-6.1-terra"
            | "gpt-6-astra"
            | "gpt-6-sol"
            | "gpt-6-luna"
    )
}

fn gemini_long_rate(model: &str) -> Option<Rates> {
    match model {
        "gemini-3.1-pro" | "gemini-3-pro" => Some([Some(4.0), Some(0.4), None, Some(18.0)]),
        "gemini-2.5-pro" => Some([Some(2.5), Some(0.25), None, Some(15.0)]),
        _ => None,
    }
}

fn provider_prefix_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(openai|anthropic|google|gemini|vertex_ai)/").unwrap())
}

fn trailing_date_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"-(\d{4}-\d\d-\d\d|\d{8})$").unwrap())
}

fn trailing_effort_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"-(?:extra-low|extra-high|x-?high|max|minimal|none|medium|high|low|thinking|trial)$").unwrap()
    })
}

fn model_family_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^(?:(?:openai|anthropic|google|gemini|vertex_ai)/)?(?:gpt|o\d+|gemini|claude)-").unwrap()
    })
}

fn display_effort_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)-(?:extra-(?:low|high)|x-?high|max|none|minimal|low|medium|high|(?:non-)?thinking)(-\d{4}-\d{2}-\d{2}|-\d{8})?$").unwrap()
    })
}

fn gemini_routing_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^((?:(?:google|gemini|vertex_ai)/)?gemini-(?:4-[a-z]+|3\.8-flash(?:-n)?))-(?:tiered|control)$").unwrap()
    })
}

/// Convert `claude-opus-5.5` -> `claude-opus-5-5` without lookbehind regex.
fn normalize_claude_dots(name: &str) -> String {
    let bytes = name.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    for i in 0..bytes.len() {
        if bytes[i] == b'.'
            && i > 0
            && bytes[i - 1].is_ascii_digit()
            && i + 1 < bytes.len()
            && bytes[i + 1].is_ascii_digit()
            && (i + 2 == bytes.len() || bytes[i + 2] == b'-')
        {
            out.push(b'-');
        } else {
            out.push(bytes[i]);
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| name.to_string())
}

fn paren_effort_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\s*\((extra[\s-]?low|extra[\s-]?high|x[\s-]?high|high|medium|low)\)$").unwrap()
    })
}

pub fn base_model(label: &str) -> String {
    let mut name = label.to_lowercase().trim().to_string();
    name = paren_effort_re().replace(&name, "-$1").into_owned();
    name = name.replace(' ', "-");
    name = provider_prefix_re().replace(&name, "").into_owned();
    name = trailing_date_re().replace(&name, "").into_owned();
    if name.starts_with("claude-") {
        name = normalize_claude_dots(&name);
    }
    // Strip trailing effort/trial suffixes (repeat once in case of e.g. `-trial-high`)
    for _ in 0..2 {
        let stripped = trailing_effort_re().replace(&name, "").into_owned();
        if stripped == name {
            break;
        }
        name = stripped;
    }
    if name == "gemini-helium" || name.starts_with("gemini-helium-") {
        name = name.replacen("gemini-helium", "gemini-4-helium", 1);
    }
    if name.starts_with("gemini-4-") {
        name = name
            .replace("-tiered", "")
            .replace("-control", "");
        if let Some(s) = name.strip_suffix("-preview") {
            name = s.to_string();
        }
    } else if name.starts_with("gemini-3.8-flash") {
        name = name.replace("-tiered", "");
    }
    match name.as_str() {
        "gpt-5-codex" => "gpt-5".to_string(),
        "gpt-5.6" => "gpt-5.6-sol".to_string(),
        _ => name,
    }
}

pub fn display_model(label: &str) -> String {
    if !model_family_re().is_match(label) {
        return label.to_string();
    }
    let mut out = display_effort_re().replace(label, "$1").into_owned();
    out = gemini_routing_re().replace(&out, "$1").into_owned();
    let lower = out.to_lowercase();
    if lower == "gemini-helium" {
        return "gemini-4-helium".to_string();
    }
    if let Some(prefix) = ["google/", "gemini/", "vertex_ai/"]
        .into_iter()
        .find(|p| lower.starts_with(p) && &lower[p.len()..] == "gemini-helium")
    {
        return format!("{prefix}gemini-4-helium");
    }
    out
}

pub fn price_for(label: &str, day: &str, input_tokens: u64, overrides: &PricingOverrides) -> Price {
    let model = base_model(label);

    if let Some(ov) = overrides.entries.get(&model) {
        let is_long = ov
            .long_threshold
            .map(|t| input_tokens > t && ov.long_rates.is_some())
            .unwrap_or(false);
        let rates = if is_long {
            ov.long_rates.unwrap()
        } else {
            ov.rates
        };
        return Price {
            model: Some(model),
            rates,
            threshold: ov.long_threshold,
            long_context: is_long,
            effective_from: None,
            effective_before: None,
        };
    }

    let mut rates = builtin_rate(&model);
    let mut cutoff: Option<&'static str> = None;

    if matches!(model.as_str(), "gemini-4-argon" | "gemini-4-carbon") {
        let c = "2026-12-01";
        cutoff = Some(c);
        rates = Some(if day < c {
            [Some(2.0), Some(0.1), None, Some(10.0)]
        } else {
            [Some(4.0), Some(0.2), None, Some(20.0)]
        });
    } else if matches!(model.as_str(), "gemini-3.8-flash" | "gemini-3.8-flash-n") {
        let c = "2027-01-01";
        cutoff = Some(c);
        rates = Some(if day < c {
            [Some(0.75), Some(0.075), None, Some(3.75)]
        } else {
            [Some(1.5), Some(0.15), None, Some(7.5)]
        });
    }

    let Some(mut resolved_rates) = rates else {
        return Price::unpriced();
    };

    let mut threshold: Option<u64> = None;
    let mut long_context = false;

    if is_openai_long(&model) {
        let t = 272_000u64;
        threshold = Some(t);
        if input_tokens > t {
            long_context = true;
            let mult = [2.0, 2.0, 2.0, 1.5];
            for (slot, m) in resolved_rates.iter_mut().zip(mult.into_iter()) {
                if let Some(v) = slot {
                    *v *= m;
                }
            }
        }
    } else if let Some(long_r) = gemini_long_rate(&model) {
        let t = 200_000u64;
        threshold = Some(t);
        if input_tokens > t {
            long_context = true;
            resolved_rates = long_r;
        }
    }

    let effective_from = cutoff.filter(|&c| day >= c).map(str::to_string);
    let effective_before = cutoff.filter(|&c| day < c).map(str::to_string);

    Price {
        model: Some(model),
        rates: resolved_rates,
        threshold,
        long_context,
        effective_from,
        effective_before,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn astra_63_short_and_long() {
        let ov = PricingOverrides::default();
        let short = price_for("gpt-6.3-astra", "2026-12-29", 100_000, &ov);
        assert_eq!(short.model.as_deref(), Some("gpt-6.3-astra"));
        assert_eq!(short.rates, [Some(8.0), Some(0.4), Some(10.0), Some(40.0)]);
        assert!(!short.long_context);
        assert_eq!(short.threshold, Some(272_000));

        let long = price_for("gpt-6.3-astra", "2026-12-29", 300_000, &ov);
        assert!(long.long_context);
        assert_eq!(long.rates, [Some(16.0), Some(0.8), Some(20.0), Some(60.0)]);

        let (cost, unpriced) = short.estimate([50_000, 50_000, 0, 10_000]);
        assert_eq!(unpriced, 0);
        // 0.05*8 + 0.05*0.4 + 0.01*40 = 0.4 + 0.02 + 0.4 = 0.82
        assert!((cost - 0.82).abs() < 1e-9);
    }

    #[test]
    fn helium_and_hydrogen_control() {
        let ov = PricingOverrides::default();
        for raw in [
            "gemini-4-helium",
            "gemini-4-helium-xhigh",
            "gemini-4-helium-high",
            "gemini-helium",
            "gemini-helium-high",
            "Gemini Helium (XHigh)",
        ] {
            let p = price_for(raw, "2026-12-29", 500_000, &ov);
            assert_eq!(p.model.as_deref(), Some("gemini-4-helium"), "raw={raw}");
            assert_eq!(p.rates, [Some(1.5), Some(0.075), None, Some(7.5)]);
            assert!(!p.long_context);
        }
        assert_eq!(display_model("gemini-helium-high"), "gemini-4-helium");
        assert_eq!(display_model("gemini-4-helium-xhigh"), "gemini-4-helium");
        assert_eq!(display_model("gemini-4-hydrogen-control"), "gemini-4-hydrogen");
        assert_eq!(
            price_for("gemini-4-hydrogen-control", "2026-12-29", 10_000, &ov)
                .model
                .as_deref(),
            Some("gemini-4-hydrogen")
        );
    }

    #[test]
    fn argon_cutoff_and_claude_dots() {
        let ov = PricingOverrides::default();
        let before = price_for("gemini-4-argon-trial", "2026-11-30", 1_000, &ov);
        assert_eq!(before.rates, [Some(2.0), Some(0.1), None, Some(10.0)]);
        assert_eq!(before.effective_before.as_deref(), Some("2026-12-01"));

        let after = price_for("gemini-4-argon", "2026-12-01", 1_000, &ov);
        assert_eq!(after.rates, [Some(4.0), Some(0.2), None, Some(20.0)]);
        assert_eq!(after.effective_from.as_deref(), Some("2026-12-01"));

        let cl = price_for("claude-opus-5.5-high", "2026-12-29", 1_000, &ov);
        assert_eq!(cl.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(cl.rates, [Some(4.0), Some(0.2), Some(5.0), Some(20.0)]);

        let f52 = price_for("claude-fable-5.2-max", "2026-12-29", 1_000, &ov);
        assert_eq!(f52.model.as_deref(), Some("claude-fable-5-2"));
        assert_eq!(f52.rates, [Some(8.0), Some(0.2), Some(10.0), Some(40.0)]);
    }

    #[test]
    fn custom_override_validation() {
        let mut ov = PricingOverrides::default();
        assert!(ov.set("custom-model", Some([None, None, None, None])).is_err());
        assert!(ov.set("custom-model", Some([Some(-1.0), None, None, None])).is_err());
        assert!(ov.set("custom-model", Some([Some(f64::NAN), None, None, None])).is_err());
        assert!(ov.set("custom-model", Some([Some(2.0), Some(0.1), None, Some(10.0)])).is_ok());
        let p = price_for("custom-model", "2026-12-29", 5_000, &ov);
        assert_eq!(p.model.as_deref(), Some("custom-model"));
        assert_eq!(p.rates, [Some(2.0), Some(0.1), None, Some(10.0)]);
        assert!(ov.set("custom-model", None).is_ok());
        assert!(price_for("custom-model", "2026-12-29", 5_000, &ov).model.is_none());
    }
}
