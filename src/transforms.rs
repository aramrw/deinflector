//! Helper constructors for building [`Rule`](crate::transformer::Rule) values used in language transform descriptors.

use std::sync::Arc;

use compact_str::CompactString;
use fancy_regex::Regex;

use crate::transformer::{DeinflectFnType, Rule, RuleMatcher, RuleType};

/// Builds a [`Rule`] for a suffix, prefix, or whole-word inflection.
///
/// # Panics
///
/// Panics if `rule_type` is [`RuleType::Other`].
pub fn inflection(
    inflected: &str,
    deinflected: &'static str,
    conditions_in: &'static [&'static str],
    conditions_out: &'static [&'static str],
    rule_type: RuleType,
) -> Rule {
    let lit = CompactString::from(inflected);
    let (matcher, deinflect_fn) = match rule_type {
        RuleType::Suffix => (RuleMatcher::Suffix(lit.clone()), DeinflectFnType::GenericSuffix),
        RuleType::Prefix => (RuleMatcher::Prefix(lit.clone()), DeinflectFnType::GenericPrefix),
        RuleType::WholeWord => (
            RuleMatcher::WholeWord(lit.clone()),
            DeinflectFnType::GenericWholeWord,
        ),
        _ => panic!(
            "{rule_type:?} is invalid, only RuleType Suffix, Prefix && WholeWord work with this fn"
        ),
    };
    Rule {
        rule_type,
        matcher,
        deinflected: Some(deinflected),
        deinflect_fn,
        inflected_str: Some(lit),
        conditions_in,
        conditions_out,
    }
}

/// Creates a Rule for stem-changing verbs (e.g., e -> ie).
/// These rules are always `RuleType::Other`.
pub fn generic_stem_change_rule(
    stem_from: &'static str,
    stem_to: &'static str,
    // The regex pattern for the ending, WITHOUT the anchor. e.g., "(o|as|a|an)"
    ending_pattern: &'static str,
    ending_to: &'static str,
    conditions_in: &'static [&'static str],
    conditions_out: &'static [&'static str],
) -> Rule {
    let is_inflected_re = format!("{stem_from}(\\p{{Ll}}*){ending_pattern}$");
    let matcher = RuleMatcher::Regex(Regex::new(&is_inflected_re).unwrap());

    let deinflect_fn = DeinflectFnType::GenericStemChange {
        stem_from,
        stem_to,
        ending_re: Arc::new(Regex::new(&format!("{ending_pattern}$")).unwrap()),
        ending_to,
    };

    Rule {
        rule_type: RuleType::Other,
        matcher,
        deinflected: None,
        deinflect_fn,
        inflected_str: Some(CompactString::from(is_inflected_re.strip_suffix('$').unwrap())),
        conditions_in,
        conditions_out,
    }
}

/// Creates a Rule for stem-changing verbs that have a special case (e.g., "jugar", "oler").
/// These rules are always `RuleType::Other`.
#[allow(clippy::too_many_arguments)]
pub fn special_cased_stem_change_rule(
    inflected_stem: &'static str,
    prefix: &'static str,
    special_stem_from: &'static str,
    special_stem_to: &'static str,
    default_stem_from: &'static str,
    default_stem_to: &'static str,
    ending_pattern: &'static str,
    ending_to: &'static str,
    conditions_in: &'static [&'static str],
    conditions_out: &'static [&'static str],
) -> Rule {
    let is_inflected_re = format!("{inflected_stem}([a-z]*){ending_pattern}$");
    let matcher = RuleMatcher::Regex(Regex::new(&is_inflected_re).unwrap());

    let deinflect_fn = DeinflectFnType::SpecialCasedStemChange {
        prefix,
        special_stem_from,
        special_stem_to,
        default_stem_from,
        default_stem_to,
        ending_re: Arc::new(Regex::new(&format!("{ending_pattern}$")).unwrap()),
        ending_to,
    };

    Rule {
        rule_type: RuleType::Other,
        matcher,
        deinflected: None,
        deinflect_fn,
        inflected_str: Some(CompactString::from(is_inflected_re.strip_suffix('$').unwrap())),
        conditions_in,
        conditions_out,
    }
}
