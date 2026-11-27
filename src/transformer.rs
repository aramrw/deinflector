//! Core language transformation engine, rule definitions, condition flags, and trace types.

use std::{
    clone,
    fmt::Display,
    sync::{Arc, LazyLock},
};

use derivative::Derivative;
use derive_more::Debug;
use fancy_regex::Regex;
use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize};
use snafu::ResultExt;
use std::collections::HashMap;

use crate::{
    descriptors::{JapanesePreProcessors, LanguageDescriptor, PreAndPostProcessors},
    en::en_transforms::{PARTICLES_DISJUNCTION, PHRASAL_VERB_WORD_DISJUNCTION},
    ja::ja_transforms::JAPANESE_TRANSFORMS_DESCRIPTOR,
    ja::japanese::is_string_partially_japanese,
    text_preprocessors::{
        ALPHABETIC_TO_HIRAGANA, ALPHANUMERIC_WIDTH_VARIANTS, COLLAPSE_EMPHATIC_SEQUENCES,
        CONVERT_HALF_WIDTH_CHARACTERS, CONVERT_HIRAGANA_TO_KATAKANA,
        NORMALIZE_COMBINING_CHARACTERS,
    },
};
/// Compiled representation of a [`Transform`] with bitflag conditions and a fast heuristic regex.
#[derive(Debug, Clone)]
pub struct InternalTransform {
    /// Transform identifier key from the [`TransformMap`].
    pub id: &'static str,
    /// Human-readable transform name.
    pub name: &'static str,
    /// Compiled rules belonging to this transform.
    pub rules: Vec<InternalRule>,
    /// Combined regex heuristic used to quickly skip inapplicable rules.
    pub heuristic: Regex,
    /// Optional human-readable description of the transform.
    pub description: Option<&'static str>,
}

/// Internal candidate chain of inflection rules produced during lookup.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InternalInflectionRuleChainCandidate {
    /// Where the inflection information originated.
    pub source: InflectionSource,
    /// Sequence of internal transform IDs applied.
    pub inflection_rules: Vec<String>,
}

/// Compiled form of a [`Rule`] with resolved condition bitmasks.
#[derive(Debug, Clone)]
pub struct InternalRule {
    /// Whether this rule matches a suffix, prefix, whole word, or custom pattern.
    pub rule_type: RuleType,
    /// Regex tested against candidate text to check applicability.
    pub is_inflected: Regex,
    /// Literal affix string for fast prefix/suffix/whole-word matching, if applicable.
    pub inflected_str: Option<String>,
    /// Replacement string used by generic deinflection functions.
    pub deinflected: &'static str,
    /// Deinflection strategy executed when this rule matches.
    pub deinflect_fn: DeinflectFnType,
    /// Bitmask of required input conditions.
    pub conditions_in: usize,
    /// Bitmask of output conditions produced after applying the rule.
    pub conditions_out: usize,
}

impl RuleDeinflectFnTrait for InternalRule {
    fn rule_type(&self) -> RuleType {
        self.rule_type
    }
    fn deinflect_fn_type(&self) -> DeinflectFnType {
        self.deinflect_fn
    }
    fn inflected(&self) -> &str {
        let str = self.is_inflected.as_str();
        (match str.ends_with('$') {
            true => &str[..str.len() - 1],
            false => str,
        }) as _
    }
    fn inflected_str(&self) -> Option<&str> {
        self.inflected_str.as_deref()
    }
    fn is_inflected_regex(&self) -> &Regex {
        &self.is_inflected
    }
    fn deinflected(&self) -> &str {
        self.deinflected
        //.expect("got no deinflected str when expected")
    }
}

/// A candidate deinflected text string together with its active conditions and step trace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransformedText {
    /// Deinflected candidate text.
    pub text: String,
    /// Bitmask of active condition flags for this candidate.
    pub conditions: usize,
    /// Sequence of transformation frames that produced this candidate.
    pub trace: Trace,
}

impl TransformedText {
    /// Constructs a [`TransformedText`] from `text`, `conditions`, and `trace`.
    pub fn create_transformed_text(text: String, conditions: usize, trace: Trace) -> Self {
        Self {
            text,
            conditions,
            trace,
        }
    }
}

/// Ordered sequence of [`TraceFrame`] steps recording how a word was deinflected.
pub type Trace = Vec<TraceFrame>;

/// A single deinflection step recorded in a [`Trace`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceFrame {
    /// Text after applying the rule.
    pub text: String,
    /// Identifier of the transform that applied.
    pub transform: String,
    /// Index of the rule within the transform.
    pub rule_index: usize,
}

/// Mapping from condition type names to bitflag masks.
pub type ConditionTypeToConditionFlagsMap = HashMap<String, u32>;

/// Compiled internal representation of a [`LanguageTransformDescriptor`].
pub struct LanguageTransformDescriptorInternal {
    transforms: Vec<InternalTransform>,
    condition_type_to_condition_flags_map: ConditionTypeToConditionFlagsMap,
    part_of_speech_to_condition_flags_map: ConditionTypeToConditionFlagsMap,
}

/// User-facing candidate chain of inflection rules and its origin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Hash, PartialOrd, Ord)]
pub struct InflectionRuleChainCandidate {
    /// Origin of the inflection rules.
    pub source: InflectionSource,
    /// Ordered list of user-facing inflection rules.
    pub inflection_rules: InflectionRuleChain,
}
impl Eq for InflectionRuleChainCandidate {}

/// Origin of an inflection rule chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum InflectionSource {
    /// Inferred algorithmically by the deinflector.
    Algorithm,
    /// Provided by a dictionary entry.
    Dictionary,
    /// Confirmed by both the algorithm and a dictionary entry.
    Both,
}

/// Ordered list of user-facing [`InflectionRule`] entries.
pub type InflectionRuleChain = Vec<InflectionRule>;

/// User-facing inflection rule name and optional description.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Eq, PartialOrd, Ord, Hash)]
pub struct InflectionRule {
    /// Display name of the inflection rule.
    pub name: String,
    /// Optional explanatory description.
    pub description: Option<String>,
}

/// Errors for [`LanguageTransformer`].
#[derive(snafu::Snafu, Debug)]
pub enum LanguageTransformerError {
    /// A transform rule referenced an invalid or unknown condition.
    #[snafu(display("invalid transform conditions: {transform_id}.rules[{index}]"))]
    InvalidConditions {
        /// Underlying condition resolution error.
        source: ConditionError,
        /// Identifier of the transform containing the invalid rule.
        transform_id: String,
        /// Zero-based index of the rule within the transform.
        index: usize,
    },
    /// Failed to construct the condition flags map.
    #[snafu(display("Failed to get conditions_flag_map: {e}"))]
    ConditionsFlagMap {
        /// Error description.
        e: String,
    },
    /// A cycle was detected while applying deinflection rules.
    #[snafu(display(
        "[cycle detected]\n  transform: [{transform_name}] rule[{j}]\n  text: {text}\n  trace: {trace:?}"
    ))]
    CycleDetected {
        /// Name of the transform where the cycle occurred.
        transform_name: String,
        /// Rule index within the transform.
        j: usize,
        /// Candidate text at the point of cycle detection.
        text: String,
        /// Trace accumulated prior to the cycle.
        trace: Vec<TraceFrame>,
    },
}

/// Errors that can occur when resolving condition definitions and bitflags.
#[derive(thiserror::Error)]
pub enum ConditionError {
    /// A referenced condition name was not found in the condition flags map.
    #[error("Map does not contain condition: ({condition:?})")]
    Missing {
        /// Index of the missing condition in the input slice.
        index: usize,
        /// Name of the missing condition.
        condition: String,
    },
    /// The provided condition types slice was empty.
    #[error("`condition_types` is empty.")]
    EmptyTypes,
    /// Sub-conditions formed a circular dependency.
    #[error("Cycle detected in sub-rule declarations. The conditions [{conditions}] form a dependency cycle. Sub-rules cannot reference each other in a loop.")]
    SubRuleCycle {
        /// Formatted cycle of condition names.
        conditions: String,
    },
    /// More than 32 distinct base conditions were registered.
    #[error("Maximum Number of Conditions was Exceeded.")]
    MaxConditions,
}

impl std::fmt::Debug for ConditionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "({self})")
    }
}

/// [`MultiLanguageTransformer`](crate::multi_language_transformer::MultiLanguageTransformer)'s inner language-specific deconjugator.
#[derive(Debug, Clone, Default)]
pub struct LanguageTransformer {
    next_flag_index: usize,
    transforms: Vec<InternalTransform>,
    condition_type_to_condition_flags_map: IndexMap<String, usize>,
    part_of_speech_to_condition_flags_map: IndexMap<String, usize>,
}

impl LanguageTransformer {
    /// Creates an empty [`LanguageTransformer`] with no descriptors loaded.
    pub fn new() -> Self {
        Self::default()
    }

    fn clear(&mut self) {
        self.next_flag_index = 0;
        self.transforms.clear();
        self.condition_type_to_condition_flags_map.clear();
        self.part_of_speech_to_condition_flags_map.clear();
    }

    /// Add a language transform descriptor to the transformer.
    pub fn add_descriptor(
        &mut self,
        descriptor: &LanguageTransformDescriptor,
    ) -> Result<(), LanguageTransformerError> {
        let transforms: &TransformMapInner = descriptor.transforms;
        let condition_entries = LanguageTransformDescriptor::_get_condition_entries(descriptor);
        let condition_flags_map = match self
            .get_condition_flags_map(condition_entries.clone(), self.next_flag_index)
        {
            Ok(cfm) => cfm,
            Err(e) => return Err(LanguageTransformerError::ConditionsFlagMap { e: e.to_string() }),
        };

        let mut transforms2: Vec<InternalTransform> = Vec::with_capacity(transforms.len());

        for entry in transforms.iter() {
            let (transform_id, transform) = entry;
            let Transform {
                name,
                description,
                rules,
                ..
            } = transform;
            let mut rules2: Vec<InternalRule> = Vec::with_capacity(rules.len());
            for (j, rule) in rules.iter().enumerate() {
                let Rule {
                    deinflect_fn,
                    rule_type,
                    is_inflected,
                    deinflected,
                    conditions_in,
                    conditions_out,
                    inflected_str,
                } = rule.clone();

                let condition_flags_in = LanguageTransformer::get_condition_flags_strict(
                    &condition_flags_map.map,
                    conditions_in,
                )
                .context(InvalidConditionsSnafu {
                    index: j,
                    transform_id: transform_id.to_string(),
                })?;

                let condition_flags_out = LanguageTransformer::get_condition_flags_strict(
                    &condition_flags_map.map,
                    conditions_out,
                )
                .context(InvalidConditionsSnafu {
                    index: j,
                    transform_id: transform_id.to_string(),
                })?;

                rules2.push(InternalRule {
                    deinflect_fn,
                    rule_type,
                    is_inflected,
                    inflected_str,
                    deinflected: deinflected.unwrap_or(""),
                    conditions_in: condition_flags_in,
                    conditions_out: condition_flags_out,
                });
            }

            let is_inflected_regex_tests = rules
                .iter()
                .map(|rule| rule.is_inflected.clone())
                .collect::<Vec<Regex>>();
            // constructing a single heuristic regex by joining all patterns with a '|'
            let combined_pattern = is_inflected_regex_tests
                .iter()
                .map(|reg_exp| reg_exp.as_str()) // get pattern (similar to .source in JS)
                .collect::<Vec<&str>>()
                .join("|");

            // compile the combined pattern into a new Regex
            let heuristic = Regex::new(&combined_pattern).unwrap();
            transforms2.push(InternalTransform {
                id: transform_id,
                name,
                description: *description,
                rules: rules2,
                heuristic,
            });
        }
        self.next_flag_index = condition_flags_map.next_flag_index;
        self.transforms.extend(transforms2);
        for ConditionMapEntry(condition_type, condition) in &condition_entries {
            if let Some(flags) = condition_flags_map.map.get(condition_type.as_str()) {
                self.condition_type_to_condition_flags_map
                    .insert(condition_type.to_string(), *flags);
                if condition.is_dictionary_form {
                    self.part_of_speech_to_condition_flags_map
                        .insert(condition_type.to_string(), *flags);
                }
            }
        }
        Ok(())
    }

    pub(crate) fn get_condition_flags_from_parts_of_speech(
        &self,
        parts_of_speech: &[impl AsRef<str>],
    ) -> usize {
        self.get_condition_flags(&self.part_of_speech_to_condition_flags_map, parts_of_speech)
    }

    pub(crate) fn get_condition_flags_from_condition_types(
        &self,
        condition_types: &[impl AsRef<str>],
    ) -> usize {
        self.get_condition_flags(&self.condition_type_to_condition_flags_map, condition_types)
    }

    pub(crate) fn get_condition_flags_from_single_condition_type<T: AsRef<str>>(
        &self,
        condition_type: T,
    ) -> usize {
        self.get_condition_flags(
            &self.condition_type_to_condition_flags_map,
            &[condition_type.as_ref()],
        )
    }

    // Excerpt from: impl LanguageTransformer
    /// https://github.com/yomidevs/yomitan/blob/c3bec65bc44a33b1b1686e5d81a6910e42889174/ext/js/language/language-transformer.js#L120C11-L120C11
    pub(crate) fn transform(&self, source_text: impl AsRef<str>) -> Vec<TransformedText> {
        let source_text = source_text.as_ref();
        let mut results = vec![TransformedText::create_transformed_text(
            source_text.to_string(),
            0,
            Vec::new(),
        )];

        let mut i = 0;
        while i < results.len() {
            let (text, conditions, trace) = {
                let entry = &results[i];
                (entry.text.clone(), entry.conditions, entry.trace.clone())
            };

            for transform in &self.transforms {
                if !transform.heuristic.is_match(&text).unwrap() {
                    continue;
                }

                let transform_id = transform.id;
                for (j, rule) in transform.rules.iter().enumerate() {
                    if !Self::conditions_match(conditions, rule.conditions_in)
                        // || !rule.is_inflected.is_match(&text).unwrap()
                        || !rule.matches_text(&text)
                    {
                        continue;
                    }

                    // Cycle detection
                    if trace.iter().any(|frame| {
                        frame.transform == transform_id
                            && frame.rule_index == j
                            && frame.text == text
                    }) {
                        let e = LanguageTransformerError::CycleDetected {
                            transform_name: transform.name.into(),
                            j,
                            text: text.clone(),
                            trace: trace.clone(),
                        };
                        eprintln!("[error]: {e}");
                        continue;
                    }

                    let new_text = rule.deinflect(&text);
                    // --- TEMPORARY DEBUGGING ---
                    // --- END DEBUGGING ---
                    let new_frame = TraceFrame {
                        transform: transform_id.into(),
                        rule_index: j,
                        text: text.clone(),
                    };
                    let new_trace = self.extend_trace(trace.clone(), new_frame);
                    results.push(TransformedText::create_transformed_text(
                        new_text.to_owned(),
                        rule.conditions_out,
                        new_trace,
                    ));
                }
            }

            i += 1;
        }

        results
    }

    pub(crate) fn extend_trace(&self, trace: Trace, new_frame: TraceFrame) -> Trace {
        let mut new_trace = vec![new_frame];
        for t in trace {
            new_trace.push(t);
        }
        new_trace
    }

    /// Resolves internal `inflection_rules` IDs into user-facing [`InflectionRuleChain`] items.
    pub fn get_user_facing_inflection_rules(
        &self,
        inflection_rules: &[String],
    ) -> InflectionRuleChain {
        inflection_rules
            .iter()
            .map(|rule| {
                let full_rule = &self
                    .transforms
                    .iter()
                    .find(|transform| transform.id == *rule);
                if let Some(full_rule) = full_rule {
                    return InflectionRule {
                        name: full_rule.name.to_string(),
                        description: full_rule
                            .description
                            .into_iter()
                            .map(|str| Some(str.to_string()))
                            .collect(),
                    };
                }
                InflectionRule {
                    name: rule.to_string(),
                    description: None,
                }
            })
            .collect()
    }

    /// If `currentConditions` is `0`, then `nextConditions` is ignored and `true` is returned.
    /// Otherwise, there must be at least one shared condition between `currentConditions` and `nextConditions`.
    pub fn conditions_match(current_conditions: usize, next_conditions: usize) -> bool {
        current_conditions == 0 || (current_conditions & next_conditions) != 0
    }

    /// Builds a [`ConditionFlagsMap`] from `conditions`, assigning unique bitflags and resolving sub-conditions.
    pub fn get_condition_flags_map(
        &self,
        conditions: Vec<ConditionMapEntry>,
        next_flag_index: usize,
    ) -> Result<ConditionFlagsMap, ConditionError> {
        const MAX_FLAG_LIMIT: usize = 32;
        let mut next_flag_index = next_flag_index;
        let mut condition_flags_map = IndexMap::with_capacity(conditions.len());
        let mut targets = conditions;
        while !targets.is_empty() {
            let mut next_targets = Vec::with_capacity(targets.len());
            let targets_len = targets.len();
            for target in targets {
                let ConditionMapEntry(condition_type, condition) = target.clone();
                let sub_conditions = condition.sub_conditions;
                let mut flags = 0;
                match sub_conditions {
                    Some(sub_conditions) => {
                        let Ok(multi_flags) = LanguageTransformer::get_condition_flags_strict(
                            &condition_flags_map,
                            sub_conditions,
                        ) else {
                            next_targets.push(target);
                            continue;
                        };
                        flags = multi_flags
                    }
                    None => {
                        if next_flag_index >= MAX_FLAG_LIMIT {
                            return Err(ConditionError::MaxConditions);
                        }
                        flags = 1 << next_flag_index;
                        next_flag_index += 1;
                    }
                }
                condition_flags_map.insert(condition_type, flags);
            }
            if next_targets.len() == targets_len {
                // Collect condition identifiers for error reporting
                let cycle_conditions: Vec<String> = next_targets
                    .iter()
                    .map(|entry| format!("{:?}", entry.0)) // Adjust based on your ConditionType's Display/Debug
                    .collect();
                return Err(ConditionError::SubRuleCycle {
                    conditions: cycle_conditions.join(" -> "),
                });
            }
            targets = std::mem::take(&mut next_targets);
        }
        Ok(ConditionFlagsMap {
            map: condition_flags_map,
            next_flag_index,
        })
    }

    /// Converts a Rule's condition flags into a single condition
    /// &\[&str\] -> usize (for InternalRule's conditions)
    pub fn get_condition_flags_strict<'a>(
        condition_flags_map: &IndexMap<String, usize>,
        condition_types: &'a [&'a str],
    ) -> Result<usize, ConditionError> {
        let mut flags = 0;

        for (index, cond_type) in condition_types.iter().enumerate() {
            let Some(flags2) = condition_flags_map.get(*cond_type) else {
                return Err(ConditionError::Missing {
                    index,
                    condition: cond_type.to_string(),
                });
            };
            flags |= flags2;
        }

        Ok(flags)
    }

    fn get_condition_flags(
        &self,
        condition_flags_map: &IndexMap<String, usize>,
        condition_types: &[impl AsRef<str>],
    ) -> usize {
        let mut flags = 0;
        for condition_type in condition_types {
            let flags2 = condition_flags_map
                .get(condition_type.as_ref())
                .copied()
                .unwrap_or(0);
            // Combine flags
            flags |= flags2;
        }
        flags
    }
}

/// Named [ConditionMapObject](https://github.com/yomidevs/yomitan/blob/37d13a8a1abc15f4e91cef5bfdc1623096855bb0/types/ext/language-transformer.d.ts#L24) in yomitan.
#[derive(Debug, Clone)]
pub struct ConditionMap(pub IndexMap<&'static str, Condition>);

impl std::ops::Deref for ConditionMap {
    type Target = IndexMap<&'static str, Condition>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// Single key-value entry in a [`ConditionMap`].
#[derive(Debug, Clone)]
pub struct ConditionMapEntry(String, Condition);

/// Static descriptor defining all conditions and transforms for a single language.
#[derive(Debug, Clone)]
pub struct LanguageTransformDescriptor {
    /// ISO language code (e.g. `"ja"`, `"en"`, `"es"`, `"de"`).
    pub language: &'static str,
    /// Map of condition identifiers to [`Condition`] definitions.
    pub conditions: &'static ConditionMap,
    /// Map of transform identifiers to [`Transform`] definitions.
    pub transforms: &'static TransformMap,
}

impl LanguageTransformDescriptor {
    /// Returns all condition entries as owned [`ConditionMapEntry`] values.
    pub fn _get_condition_entries(&self) -> Vec<ConditionMapEntry> {
        self.conditions
            .iter()
            .map(|(str, cond)| ConditionMapEntry(str.to_string(), cond.to_owned()))
            .collect()
    }
}

/// Resolved mapping from condition names to bitmasks alongside the next free bit index.
#[derive(Debug, Clone, PartialEq)]
pub struct ConditionFlagsMap {
    /// Mapping from condition identifier to bitmask.
    pub map: IndexMap<String, usize>,
    /// Next unused bit index.
    pub next_flag_index: usize,
}

/// Definition of a grammatical or part-of-speech condition used to constrain rule chaining.
#[derive(Debug, Clone)]
//#[serde(rename_all = "camelCase")]
pub struct Condition {
    /// Human-readable condition name.
    pub name: &'static str,
    /// Whether this condition corresponds to a dictionary-form part of speech.
    pub is_dictionary_form: bool,
    /// Optional localized names for this condition.
    pub i18n: Option<Vec<RuleI18n>>,
    /// Optional list of sub-condition keys whose bitflags are combined for this condition.
    pub sub_conditions: Option<&'static [&'static str]>,
}

#[derive(thiserror::Error, Clone, Debug, Deserialize)]
enum DeserializeTransformMapError {
    #[error("failed to deserialize transform map")]
    Failed,
}

type TransformMapInner = IndexMap<&'static str, Transform>;
/// Ordered map of transform identifiers to [`Transform`] definitions (`TransformMapObject` in Yomitan).
#[derive(Debug, Clone)]
pub struct TransformMap(pub TransformMapInner);

// impl<'de> Deserialize<'de> for TransformMap {
//     fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
//     where
//         D: Deserializer<'de>,
//     {
//         // Use the IndexMap's deserialization
//         let inner = TransformMapInner::deserialize(deserializer)?;
//         Ok(TransformMap(inner))
//     }
// }

impl std::ops::Deref for TransformMap {
    type Target = TransformMapInner;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

/// A named group of deinflection [`Rule`]s representing a grammatical transformation.
#[derive(Debug, Clone)]
pub struct Transform {
    /// Human-readable transform name.
    pub name: &'static str,
    /// Optional description or example of the transformation.
    pub description: Option<&'static str>,
    /// Optional localized transform names and descriptions.
    pub i18n: Option<Vec<TransformI18n>>,
    /// Rules belonging to this transform.
    pub rules: Vec<Rule>,
}

/// Localized name and description for a [`Transform`].
#[derive(Debug, Clone)]
pub struct TransformI18n {
    /// ISO language code of the localization.
    pub language: &'static str,
    /// Localized transform name.
    pub name: &'static str,
    /// Optional localized description.
    pub description: Option<&'static str>,
}

impl Display for DeinflectFnType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
/// Holds every deinflect variant.
#[derive(Debug, Clone, Copy, Derivative)]
#[derivative(PartialEq, Eq)]
pub enum DeinflectFnType {
    /// Replace a trailing suffix using `inflected` / `deinflected`.
    GenericSuffix,
    /// Replace a leading prefix using `inflected` / `deinflected`.
    GenericPrefix,
    /// Replace an exact whole-word match using `inflected` / `deinflected`.
    GenericWholeWord,
    /// English phrasal verb inflection builder.
    EnCreatePhrasalVerbInflection,
    /// English phrasal verb with an interposed object.
    EnPhrasalVerbInterposedObjectRule,
    /// Stem-changing rule parameterized by stem and ending regexes.
    GenericStemChange {
        /// Inflected stem substring to replace.
        stem_from: &'static str,
        /// Dictionary-form stem replacement.
        stem_to: &'static str,
        /// Regex matching the inflected ending.
        #[derivative(PartialEq(compare_with = "partialeq_static_regex"))]
        ending_re: &'static Regex,
        /// Dictionary-form ending replacement.
        ending_to: &'static str,
    },
    /// Stem-changing rule with a special-cased prefix/stem override (e.g. Spanish *jugar*, *oler*).
    SpecialCasedStemChange {
        /// Prefix triggering the special stem replacement.
        prefix: &'static str,
        /// Special-case inflected stem.
        special_stem_from: &'static str,
        /// Special-case dictionary stem.
        special_stem_to: &'static str,
        /// Default inflected stem.
        default_stem_from: &'static str,
        /// Default dictionary stem.
        default_stem_to: &'static str,
        /// Regex matching the inflected ending.
        #[derivative(PartialEq(compare_with = "partialeq_static_regex"))]
        ending_re: &'static Regex,
        /// Dictionary-form ending replacement.
        ending_to: &'static str,
    },
    /// Spanish pronominal verb rule.
    Pronominal,
    /// Spanish enclitic pronoun and accent stripping rule.
    EsStripEncliticAndAccent,
    /// German separated verb prefix rule.
    DeSeparatedPrefix,
    /// German basic past participle (`ge-`) rule.
    DeBasicPastParticiple,
    /// German separable verb past participle (`-ge-`) rule.
    DeSeparablePastParticiple,
}

/// Compares two `&'static Regex` references by their pattern strings.
pub fn partialeq_static_regex(x: &&'static Regex, y: &&'static Regex) -> bool {
    x.as_str() == y.as_str()
}

/// Trait for Rule's to deinflect text
/// Provides `deinflect(&self, &str)` trait method
/// Used in [`LanguageTransformer`]'s `.transform()` method
pub trait RuleDeinflectFnTrait: 'static {
    /// Returns the rule's [`RuleType`].
    fn rule_type(&self) -> RuleType;
    /// Returns the rule's [`DeinflectFnType`] deinflection strategy.
    fn deinflect_fn_type(&self) -> DeinflectFnType;
    /// Returns the inflected pattern string without a trailing `$` anchor.
    fn inflected(&self) -> &str;
    /// Returns the literal affix string, if available.
    fn inflected_str(&self) -> Option<&str>;
    /// Returns the compiled `is_inflected` regular expression.
    fn is_inflected_regex(&self) -> &Regex;
    /// Returns the replacement string used by generic rules.
    fn deinflected(&self) -> &str;

    /// Fast literal match for Suffix, Prefix, and WholeWord rules when `inflected_str` is present,
    /// falling back to `is_inflected_regex()` only for `RuleType::Other`.
    fn matches_text(&self, text: &str) -> bool {
        if let Some(lit) = self.inflected_str() {
            match self.rule_type() {
                RuleType::Suffix => return text.ends_with(lit),
                RuleType::Prefix => return text.starts_with(lit),
                RuleType::WholeWord => return text == lit,
                RuleType::Other => {}
            }
        }
        self.is_inflected_regex().is_match(text).unwrap()
    }

    /// Matches on [`DeinflectFnType`]
    fn deinflect(&self, text: &str) -> String {
        match self.deinflect_fn_type() {
            DeinflectFnType::GenericSuffix => self.deinflect_generic_suffix(text),
            DeinflectFnType::GenericPrefix => self.deinflect_generic_prefix(text),
            DeinflectFnType::GenericWholeWord => self.deinflected().to_string(),
            DeinflectFnType::EnCreatePhrasalVerbInflection => {
                self.english_create_phrasal_verb_inflection_deinflect(text)
            }
            DeinflectFnType::EnPhrasalVerbInterposedObjectRule => {
                Self::english_create_phrasal_verb_interposed_object_rule(text)
            }
                // Destructure the enum to get the 'replacement' value
            DeinflectFnType::Pronominal => {
                let regex_to_use = self.is_inflected_regex();

                // .captures() to get the groups explicitly.
                // unwrap because this function is only called
                // after a successful `is_match` check (in transform())
                let captures = regex_to_use.captures(text).unwrap().unwrap();

                // group 0 is the full match, 
                // 1 is the pronoun, 2 is the stem, 3 is the ending.
                let verb_stem = captures.get(2).unwrap().as_str();
                let verb_ending = captures.get(3).unwrap().as_str();
                format!("{}{}{}", verb_stem, verb_ending, "se")
            }
            DeinflectFnType::EsStripEncliticAndAccent => {
                let captures = self.is_inflected_regex().captures(text).unwrap().unwrap();
                let stem = captures.get(1).unwrap().as_str();
                stem.chars()
                    .map(|c| match c {
                        'á' => 'a',
                        'é' => 'e',
                        'í' => 'i',
                        'ó' => 'o',
                        'ú' => 'u',
                        other => other,
                    })
                    .collect()
            }
            DeinflectFnType::DeSeparatedPrefix => {
                let captures = self.is_inflected_regex().captures(text).unwrap().unwrap();
                let verb = captures.get(1).unwrap().as_str();
                format!("{verb} {}", self.deinflected())
            }
            DeinflectFnType::DeBasicPastParticiple => {
                let captures = self.is_inflected_regex().captures(text).unwrap().unwrap();
                let stem = captures.get(1).unwrap().as_str();
                format!("{stem}{}", self.deinflected())
            }
            DeinflectFnType::DeSeparablePastParticiple => {
                let captures = self.is_inflected_regex().captures(text).unwrap().unwrap();
                let prefix = captures.get(1).unwrap().as_str();
                let stem = captures.get(2).unwrap().as_str();
                format!("{prefix}{stem}{}", self.deinflected())
            }

            // Destructure to get all the stem-change parameters
            DeinflectFnType::GenericStemChange { stem_from, stem_to, ending_re, ending_to } => {
                self.deinflect_generic_stem_change(text, stem_from, stem_to, ending_re, ending_to)
            }

            // Destructure to get all the special-cased stem-change parameters
            DeinflectFnType::SpecialCasedStemChange {
                prefix,
                special_stem_from,
                special_stem_to,
                default_stem_from,
                default_stem_to,
                ending_re,
                ending_to
            } => {
                self.deinflect_special_cased_stem_change(
                    text,
                    prefix,
                    special_stem_from,
                    special_stem_to,
                    default_stem_from,
                    default_stem_to,
                    ending_re,
                    ending_to
                )
            }
                _ => panic!(
                    "failed to call `.deinflect(${text})` because deinflect function has not been implemented yet for: {}",
                    self.deinflect_fn_type()
                ),
        }
    }

    /// Deinflects a verb with a standard stem change (e.g., e->ie, o->ue).
    /// This is a direct translation of the JS logic: term.replace(stem, ...).replace(ending, ...)
    fn deinflect_generic_stem_change(
        &self,
        text: &str,
        stem_from: &'static str,
        stem_to: &'static str,
        ending_re: &'static Regex,
        ending_to: &'static str,
    ) -> String {
        // Step 1: Replicate `term.replace(/ie/, 'e')`
        // This replaces the *first* occurrence of the stem, exactly like the JS.
        let after_stem_replace = text.replacen(stem_from, stem_to, 1);

        // Step 2: Replicate `.replace(/(e|es|e|en)$/, 'ar')`
        // let ending_regex = Regex::new(ending_re).expect("Invalid ending regex in rule");
        // let final_text = ending_regex.replace(&after_stem_replace, ending_to);
        let final_text = ending_re.replace(&after_stem_replace, ending_to);

        final_text.to_string()
    }

    /// Deinflects a stem-changing verb that has a special case,
    /// like "jugar" (u->ue) or "oler" (o->hue).
    fn deinflect_special_cased_stem_change(
        &self,
        text: &str,
        special_case_prefix: &'static str,
        special_stem_from: &'static str,
        special_stem_to: &'static str,
        default_stem_from: &'static str,
        default_stem_to: &'static str,
        ending_re: &'static Regex,
        ending_to: &'static str,
    ) -> String {
        let (stem_from, stem_to) = if text.starts_with(special_case_prefix) {
            // --- SPECIAL CASE --- (e.g., term is "jueguen")
            (special_stem_from, special_stem_to)
        } else {
            // --- DEFAULT CASE --- (e.g., term is "cuenten")
            (default_stem_from, default_stem_to)
        };

        // The logic is now identical to the generic function, just with the chosen parameters.

        // Step 1: Replace the stem (e.g., "ue" with "u" for jugar, or "ue" with "o" for contar)
        let after_stem_replace = text.replacen(stem_from, stem_to, 1);

        // Step 2: Replace the ending
        // let ending_regex = Regex::new(ending_re).expect("Invalid ending regex in rule");
        // let final_text = ending_regex.replace(&after_stem_replace, ending_to);
        let final_text = ending_re.replace(&after_stem_replace, ending_to);

        final_text.to_string()
    }

    /// Deinflects a reflexive verb by replacing the pronoun with "se".
    /// This translates the JS: term.replace(REFLEXIVE_PATTERN, '$1se')
    fn deinflect_pronominal(&self, text: &str, replacement: &'static str) -> String {
        let regex_to_use = &self.is_inflected_regex();
        regex_to_use.replace(text, replacement).to_string()
    }

    // either one of these might be correct, needs more testing
    // fn deinflect_generic_suffix(&self, text: &str) -> String {
    //     let inflected_pattern = self.inflected();
    //     // Remove the trailing '$' if it exists.
    //     let inflected_literal = if inflected_pattern.ends_with('$') {
    //         &inflected_pattern[..inflected_pattern.len() - 1]
    //     } else {
    //         inflected_pattern
    //     };
    //     let deinflected_suffix = self.deinflected();
    //     let base = if text.len() >= inflected_literal.len() {
    //         &text[..text.len() - inflected_literal.len()]
    //     } else {
    //         ""
    //     };
    //     format!("{base}{deinflected_suffix}")
    // }

    /// Replaces a matching trailing suffix on `text` with `self.deinflected()`.
    fn deinflect_generic_suffix(&self, text: &str) -> String {
        let deinflected_suffix = self.deinflected();
        if let Some(inflected_literal_suffix) = self.inflected_str() {
            if let Some(stem) = text.strip_suffix(inflected_literal_suffix) {
                return format!("{stem}{deinflected_suffix}");
            }
        }
        let regex = self.is_inflected_regex();
        // Use the regex to replace the matched suffix. This is guaranteed to be correct.
        regex.replace(text, deinflected_suffix).to_string()
    }

    /// Replaces a matching leading prefix on `text` with `self.deinflected()`.
    fn deinflect_generic_prefix(&self, text: &str) -> String {
        let deinflected_prefix = self.deinflected();
        // GET THE LITERAL PREFIX HERE
        // (e.g., from self.inflected_str().unwrap() or similar) ***
        let inflected_literal_prefix = self
            .inflected_str()
            .expect("Prefix rule missing literal prefix");
        // Use strip_prefix - it's safer as it CHECKS if the text starts with the prefix
        if let Some(slice) = text.strip_prefix(inflected_literal_prefix) {
            format!("{deinflected_prefix}{slice}")
        } else {
            // This shouldn't happen if is_inflected matched, but it's good to be safe
            text.to_string()
        }
    }

    /// [`DeinflectFnType::EnCreatePhrasalVerbInflection`]
    fn english_create_phrasal_verb_inflection_deinflect(&self, text: &str) -> String {
        let inflected = self.inflected_str().unwrap();
        let deinflected = self.deinflected();
        if let Some((verb, rest)) = text.split_once(' ') {
            if let Some(stem) = verb.strip_suffix(inflected) {
                return format!("{stem}{deinflected} {rest}");
            }
        }
        // Fallback to regex if called outside standard phrasal verb match:
        let pattern = format!(
            r"(?<=){}(?= (?:{}))",
            fancy_regex::escape(inflected),
            &*PHRASAL_VERB_WORD_DISJUNCTION
        );
        let re = Regex::new(&pattern).unwrap();
        let res = re.replace(text, deinflected).to_string();
        res
    }

    /// [`DeinflectFnType::EnPhrasalVerbInterposedObjectRule`]
    /// `self` is not necessary for this fn
    fn english_create_phrasal_verb_interposed_object_rule(term: &str) -> String {
        // let pattern = format!(
        //     r"(?<=\w) (?:(?!\b({})\b).)+ (?=(?:{}))",
        //     &*PHRASAL_VERB_WORD_DISJUNCTION, &*PARTICLES_DISJUNCTION
        // );
        // let re = Regex::new(&pattern).unwrap();
        // re.replace(term, " ").to_string()
        static INTERPOSED_OBJECT_RE: LazyLock<Regex> = LazyLock::new(|| {
            let pattern = format!(
                r"(?<=\w) (?:(?!\b({})\b).)+ (?=(?:{}))",
                &*PHRASAL_VERB_WORD_DISJUNCTION, &*PARTICLES_DISJUNCTION
            );
            Regex::new(&pattern).unwrap()
        });
        INTERPOSED_OBJECT_RE.replace(term, " ").to_string()
    }
}

fn regex_default() -> Regex {
    Regex::new(r"\d").unwrap()
}

/// Legacy type alias for [`Rule`].
pub type SuffixRule = Rule;

// #[derive(Debug, Clone)]
// pub struct SuffixRule {
//     //#[serde(rename = "type")]
//     pub rule_type: RuleType,
//     // Use custom deserialization function for `Regex`
//     //#[serde(deserialize_with = "deserialize_regex")]
//     pub is_inflected: fancy_regex::Regex,
//     pub inflected_str: Option<String>,
//     pub deinflected: &'static str,
//     pub deinflect_fn: DeinflectFnType,
//     pub conditions_in: &'static [&'static str],
//     pub conditions_out: &'static [&'static str],
// }
//
// impl RuleDeinflectFnTrait for SuffixRule {
//     fn deinflect_fn_type(&self) -> DeinflectFnType {
//         self.deinflect_fn
//     }
//     fn is_inflected_regex(&self) -> &Regex {
//         &self.is_inflected
//     }
//     fn inflected(&self) -> &str {
//         let str = self.is_inflected.as_str();
//         let res = (match str.ends_with('$') {
//             true => &str[..str.len() - 1],
//             false => str,
//         }) as _;
//         //dbug!(("getting inflected() from trait: {res}"));
//         res
//     }
//     fn inflected_str(&self) -> Option<&str> {
//         self.inflected_str.as_deref()
//     }
//     fn deinflected(&self) -> &'static str {
//         self.deinflected
//     }
// }
//
// impl PartialEq for SuffixRule {
//     fn eq(&self, other: &Self) -> bool {
//         self.rule_type == other.rule_type
//             && self.is_inflected.as_str() == other.is_inflected.as_str()
//             && self.deinflected == other.deinflected
//             && self.deinflect_fn == other.deinflect_fn
//             && self.conditions_in == other.conditions_in
//             && self.conditions_out == other.conditions_out
//     }
// }

/// Custom deserialization function for javascript Regex.
///
/// Note: If `RegExp.prototype.toJSON()` isn't used to serialize the regex,
/// it will default to an object: `{}`.
///> {"rgx":"/qux$/gi","date":"2014-03-21T23:11:33.749Z"}"
fn deserialize_regex<'de, D>(deserializer: D) -> Result<Regex, D::Error>
where
    D: Deserializer<'de>,
{
    let s: serde_json::Value = Deserialize::deserialize(deserializer)?;
    if let serde_json::Value::Object(obj) = s {
        if let Some(re_val) = obj.get("rgx") {
            if let serde_json::Value::String(re_str) = re_val {
                return Regex::new(re_str).map_err(serde::de::Error::custom);
            }
            unreachable!();
        }
        let def = Regex::new(r"").unwrap();
        return Ok(def);
    }
    panic!("'isInflected': was expected to be a regex object, found {s:?}");
}

#[cfg(test)]
mod suffix_rule {
    use std::sync::Arc;

    use super::{RuleType, SuffixRule};
    use fancy_regex::Regex;
}

/// Shared boxed deinflection closure type.
pub type DeinflectFn = Arc<dyn Fn(&str) -> String>;

/// A single deinflection rule belonging to a [`Transform`].
#[derive(Debug, Clone, Derivative)]
#[derivative(PartialEq)]
pub struct Rule {
    /// How this rule matches text (suffix, prefix, whole word, or custom).
    pub rule_type: RuleType,
    /// If this regex evaluates to `true`, deinflection will be attempted.
    //#[derivative(PartialEq = "ignore")]
    #[derivative(PartialEq(compare_with = "partialeq_regex"))]
    pub is_inflected: Regex,
    /// Literal affix string without regex anchors/metacharacters, if available.
    pub inflected_str: Option<String>,
    /// Target replacement string for generic suffix/prefix/whole-word rules.
    pub deinflected: Option<&'static str>,
    /// Deinflection strategy to apply when the rule matches.
    pub deinflect_fn: DeinflectFnType,
    /// Condition names required on the input text.
    pub conditions_in: &'static [&'static str],
    /// Condition names produced on the deinflected output text.
    pub conditions_out: &'static [&'static str],
}

/// Compares two [`Regex`] instances by their pattern strings.
pub fn partialeq_regex(x: &Regex, y: &Regex) -> bool {
    let xstr = x.as_str();
    let ystr = y.as_str();
    xstr == ystr
}

impl RuleDeinflectFnTrait for Rule {
    fn rule_type(&self) -> RuleType {
        self.rule_type
    }
    fn deinflect_fn_type(&self) -> DeinflectFnType {
        self.deinflect_fn
    }
    fn is_inflected_regex(&self) -> &Regex {
        &self.is_inflected
    }
    fn inflected(&self) -> &str {
        let str = self.is_inflected.as_str();
        (match str.ends_with('$') {
            true => &str[..str.len() - 1],
            false => str,
        }) as _
    }
    fn inflected_str(&self) -> Option<&str> {
        self.inflected_str.as_deref()
    }
    fn deinflected(&self) -> &'static str {
        // self.deinflected
        //     .expect("<self.deinflected: &str> cannot be called on a Rule, you might have meant to pass a SuffixRule")
        self.deinflected.unwrap_or("")
    }
}

// impl From<SuffixRule> for Rule {
//     fn from(suffix: SuffixRule) -> Self {
//         Self {
//             rule_type: suffix.rule_type,
//             is_inflected: suffix.is_inflected,
//             inflected_str: suffix.inflected_str,
//             deinflected: Some(suffix.deinflected),
//             deinflect_fn: suffix.deinflect_fn,
//             conditions_in: suffix.conditions_in,
//             conditions_out: suffix.conditions_out,
//         }
//     }
// }
//
// impl From<Rule> for SuffixRule {
//     fn from(x: Rule) -> Self {
//         Self {
//             rule_type: x.rule_type,
//             is_inflected: x.is_inflected,
//             inflected_str: x.inflected_str,
//             deinflected: x.deinflected.unwrap_or(""),
//             deinflect_fn: x.deinflect_fn,
//             conditions_in: x.conditions_in,
//             conditions_out: x.conditions_out,
//         }
//     }
// }

/// Localized display name for a [`Condition`].
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct RuleI18n {
    /// ISO language code of the localization.
    pub language: &'static str,
    /// Localized condition name.
    pub name: &'static str,
}

/// Classification of how a [`Rule`] matches candidate text.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub enum RuleType {
    /// Matches at the end of a word.
    Suffix,
    /// Matches at the start of a word.
    Prefix,
    /// Matches the entire word.
    WholeWord,
    /// Uses a custom regex/deinflection strategy.
    Other,
}

#[cfg(test)]
mod language_transformer_tests {

    use crate::ja::ja_transforms::JAPANESE_TRANSFORMS_DESCRIPTOR;

    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn add_descriptor() {
        let mut lt = LanguageTransformer::new();
        lt.add_descriptor(&JAPANESE_TRANSFORMS_DESCRIPTOR).unwrap();
        #[rustfmt::skip]
        let assert_postcfm: IndexMap<String, usize> = IndexMap::from_iter([("v1".into(), 3), ("v5".into(), 28), ("vk".into(), 32), ("vs".into(), 64), ("vz".into(), 128), ("adj-i".into(), 256)]);
        #[rustfmt::skip]
        let assert_cttcfm: IndexMap<String, usize> = IndexMap::from_iter([("v".into(), 255), ("v1".into(), 3), ("v1d".into(), 1), ("v1p".into(), 2), ("v5".into(), 28), ("v5d".into(), 4), ("v5s".into(), 24), ("v5ss".into(), 8), ("v5sp".into(), 16), ("vk".into(), 32), ("vs".into(), 64), ("vz".into(), 128), ("adj-i".into(), 256), ("-ます".into(), 512), ("-ません".into(), 1024), ("-て".into(), 2048), ("-ば".into(), 4096), ("-く".into(), 8192), ("-た".into(), 16384), ("-ん".into(), 32768), ("-なさい".into(), 65536), ("-ゃ".into(), 131072)]);
        assert_eq!(lt.next_flag_index, 18);
        assert_eq!(lt.transforms.len(), 53);
        assert_eq!(lt.part_of_speech_to_condition_flags_map, assert_postcfm);
        assert_eq!(lt.condition_type_to_condition_flags_map, assert_cttcfm);
    }

    #[test]
    /// # Relevent
    ///
    /// [`crate::language::ja::transforms::TRANSFORMS`]
    /// [`crate::language::transforms::irregular_verb_suffix_inflections`]
    fn rules() {
        #[rustfmt::skip]
        const JS: [usize; 53] = [ 11, 11, 17, 17, 17, 2, 16, 17, 17, 17, 16, 37, 36, 37, 16, 16, 16, 16, 16, 16, 16, 16, 1, 19, 17, 20, 35, 18, 1, 16, 39, 17, 14, 8, 18, 17, 9, 6, 8, 1, 2, 1, 41, 5, 1, 6, 15, 15, 15, 15, 11, 11, 11];

        let rust: Vec<(&str, usize)> = JAPANESE_TRANSFORMS_DESCRIPTOR
            .transforms
            .iter()
            .map(|(_id, transform)| (transform.name, transform.rules.len()))
            .collect();
        JS.iter().zip(rust.iter()).for_each(|(test, transform)| {
            assert_eq!(transform.1, *test, "failed on: (TF: {} )", transform.0,);
        });
    }

    #[test]
    fn transform() {
        let mut lt = LanguageTransformer::new();
        lt.add_descriptor(&JAPANESE_TRANSFORMS_DESCRIPTOR).unwrap();

        #[rustfmt::skip]
        let tests = [TransformedText { text: "愛しくありません".to_string(), conditions: 0, trace: vec![] }, TransformedText { text: "愛しくありませる".to_string(), conditions: 3, trace: vec![TraceFrame { transform: "-ん".to_string(), rule_index: 0, text: "愛しくありません".to_string() }] }, TransformedText { text: "愛しくありまする".to_string(), conditions: 64, trace: vec![TraceFrame { transform: "-ん".to_string(), rule_index: 11, text: "愛しくありません".to_string() }] }, TransformedText { text: "愛しくあります".to_string(), conditions: 512, trace: vec![TraceFrame { transform: "negative".to_string(), rule_index: 17, text: "愛しくありません".to_string() }] }, TransformedText { text: "愛しくありむ".to_string(), conditions: 28, trace: vec![TraceFrame { transform: "causative".to_string(), rule_index: 7, text: "愛しくありませる".to_string() }, TraceFrame { transform: "-ん".to_string(), rule_index: 0, text: "愛しくありません".to_string() }] }, TransformedText { text: "愛しくあります".to_string(), conditions: 4, trace: vec![TraceFrame { transform: "potential".to_string(), rule_index: 4, text: "愛しくありませる".to_string() }, TraceFrame { transform: "-ん".to_string(), rule_index: 0, text: "愛しくありません".to_string() }] }, TransformedText { text: "愛しくありる".to_string(), conditions: 3, trace: vec![TraceFrame { transform: "-ます".to_string(), rule_index: 0, text: "愛しくあります".to_string() }, TraceFrame { transform: "negative".to_string(), rule_index: 17, text: "愛しくありません".to_string() }] }, TransformedText { text: "愛しくある".to_string(), conditions: 4, trace: vec![TraceFrame { transform: "-ます".to_string(), rule_index: 9, text: "愛しくあります".to_string() }, TraceFrame { transform: "negative".to_string(), rule_index: 17, text: "愛しくありません".to_string() }] }, TransformedText { text: "愛しい".to_string(), conditions: 256, trace: vec![TraceFrame { transform: "-ます".to_string(), rule_index: 16, text: "愛しくあります".to_string() }, TraceFrame { transform: "negative".to_string(), rule_index: 17, text: "愛しくありません".to_string() }] }];

        let tt = lt.transform("愛しくありません");
        for (i, expected) in tests.iter().enumerate() {
            if let Some(actual) = tt.get(i) {
                assert_eq!(actual, expected);
            } else {
                panic!(
                    "rust transform result ({}) contains less transformed strings than the javascript test cases ({})",
                    tt.len(),
                    tests.len(),
                );
            }
        }
    }

    #[test]
    fn get_condition_flags_map() {
        let assert_map = ConditionFlagsMap {
            map: IndexMap::from_iter([
                ("v1d".to_string(), 1),
                ("v1p".to_string(), 2),
                ("v5d".to_string(), 4),
                ("v5ss".to_string(), 8),
                ("v5sp".to_string(), 16),
                ("vk".to_string(), 32),
                ("vs".to_string(), 64),
                ("vz".to_string(), 128),
                ("adj-i".to_string(), 256),
                ("-ます".to_string(), 512),
                ("-ません".to_string(), 1024),
                ("-て".to_string(), 2048),
                ("-ば".to_string(), 4096),
                ("-く".to_string(), 8192),
                ("-た".to_string(), 16384),
                ("-ん".to_string(), 32768),
                ("-なさい".to_string(), 65536),
                ("-ゃ".to_string(), 131072),
                ("v1".to_string(), 3),
                ("v5s".to_string(), 24),
                ("v5".to_string(), 28),
                ("v".to_string(), 255),
            ]),
            next_flag_index: 18,
        };

        let lt = LanguageTransformer::new();
        let conditions: Vec<ConditionMapEntry> =
            LanguageTransformDescriptor::_get_condition_entries(&JAPANESE_TRANSFORMS_DESCRIPTOR);
        let condition_flags_map: ConditionFlagsMap =
            LanguageTransformer::get_condition_flags_map(&lt, conditions, lt.next_flag_index)
                .unwrap();
        assert_eq!(condition_flags_map, assert_map);
    }
}
