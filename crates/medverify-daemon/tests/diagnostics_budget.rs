//! Enumerates every wire value one violation can produce at each diagnostic level and checks
//! the information it carries against the level's ceiling: 1, 5, 9.3 and 15.3 bits.

use medverify_daemon::config::{Config, ConfigError};
use medverify_daemon::diagnostics::{
    agent_view, agent_view_vocabulary, diagnostics, wire_vocabulary, Code, Domain, Level,
    LevelError, Locator, Violation,
};
use serde_json::Value;
use std::path::Path;

#[test]
fn every_level_stays_within_its_bit_ceiling() {
    let mut previous = 0.0;
    for level in Level::ALL {
        let values = wire_vocabulary(level);
        let bits = (values.len() as f64).log2();
        println!(
            "{}: {} distinct values, {bits:.3} bits (ceiling {})",
            level.as_str(),
            values.len(),
            level.ceiling_bits()
        );
        assert!(
            bits <= level.ceiling_bits(),
            "{} carries {bits:.3} bits",
            level.as_str()
        );
        assert!(bits >= previous, "levels must not lose information");
        previous = bits;
    }
    assert_eq!(wire_vocabulary(Level::L0), ["pass", "fail"]);
    assert_eq!(wire_vocabulary(Level::L1).len(), Code::ALL.len());
}

#[test]
fn ceilings_match_the_published_limits() {
    let ceilings: Vec<f64> = Level::ALL
        .iter()
        .map(|level| level.ceiling_bits())
        .collect();
    assert_eq!(ceilings, [1.0, 5.0, 9.3, 15.3]);
    assert_eq!(Level::DEFAULT, Level::L2);
}

#[test]
fn level_four_is_rejected_at_configuration_and_on_the_wire() {
    assert_eq!(Level::parse("L4"), Err(LevelError::Prohibited));
    for value in ["L5", "l2", "", "verbose"] {
        assert_eq!(Level::parse(value), Err(LevelError::Unknown), "{value}");
    }
    let config = format!(
        "listen = \"tcp:127.0.0.1:0\"\nsigning_key = \"stdin\"\nquarter = \"2026q4\"\nrunner_token_sha256 = \"{}\"\nindex_dir = \"i\"\nicd10_set = \"s\"\naudit_dir = \"a\"\ndiagnostic_level = \"L4\"\n",
        "0".repeat(64)
    );
    assert!(matches!(
        Config::parse(&config, Path::new(".")),
        Err(ConfigError::ProhibitedLevel)
    ));
}

#[test]
fn wire_values_carry_only_vocabulary_text() {
    for level in [Level::L1, Level::L2, Level::L3] {
        for value in wire_vocabulary(level) {
            let entry: Value = serde_json::from_str(&value).unwrap();
            let object = entry.as_object().unwrap();
            let allowed: &[&str] = match level {
                Level::L1 => &["code"],
                Level::L2 => &["code", "locator"],
                _ => &["clause", "code", "locator"],
            };
            assert_eq!(
                object.keys().map(String::as_str).collect::<Vec<_>>(),
                allowed,
                "{value}"
            );
            // No modifier values, timestamps, clinical values or prose.
            for text in object.values() {
                let text = text.as_str().unwrap();
                assert!(text.len() <= 40, "{text}");
                assert!(
                    text.bytes().all(|b| b.is_ascii_lowercase()
                        || b.is_ascii_digit()
                        || matches!(b, b'_' | b'-' | b'.' | b':' | b'>')),
                    "{text}"
                );
            }
        }
    }
}

#[test]
fn responses_repeat_nothing_and_stop_at_the_cap() {
    let violations: Vec<Violation> = (0..40)
        .map(|index| Violation::new(Domain::Ncci, Code::MueLineExceeded, Locator::at(index)))
        .collect();
    let list = diagnostics(Level::L2, &violations).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 16);
    let repeated = vec![Violation::new(Domain::Ncci, Code::MueSplit, Locator::at(0)); 5];
    assert_eq!(
        diagnostics(Level::L1, &repeated)
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert!(diagnostics(Level::L0, &repeated).is_none());
}

#[test]
fn the_agent_view_is_the_whole_forwardable_answer_and_stays_within_budget() {
    for level in Level::ALL {
        let views = agent_view_vocabulary(level);
        let bits = (views.len() as f64).log2();
        println!(
            "{} agent view: {} values, {bits:.3} bits",
            level.as_str(),
            views.len()
        );
        assert!(
            bits <= level.ceiling_bits(),
            "{} view: {bits:.3} bits",
            level.as_str()
        );
        for view in &views {
            let value: Value = serde_json::from_str(view).unwrap();
            let keys: Vec<&str> = value
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            let expected: &[&str] = if level == Level::L0 {
                &["verdict"]
            } else {
                &["diagnostics", "verdict"]
            };
            assert_eq!(keys, expected, "{view}");
            assert!(
                !view.contains("receipt") && !view.contains("level"),
                "{view}"
            );
        }
    }
    assert_eq!(
        agent_view_vocabulary(Level::L0),
        [r#"{"verdict":"fail"}"#, r#"{"verdict":"pass"}"#]
    );
    let one = Violation::new(Domain::Ncci, Code::MueSplit, Locator::at(1));
    assert_eq!(
        agent_view(Level::L2, false, &[one]),
        serde_json::json!({"verdict": "fail", "diagnostics": [{"code": "mue_split", "locator": "entry:2"}]})
    );
}
