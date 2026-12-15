//! Inert, bounded planner output for automatic triage.

use serde::de::{value::MapAccessDeserializer, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::HashSet;
use std::fmt;
use std::marker::PhantomData;

const MAX_OUTPUT_BYTES: usize = 32 * 1024;
pub(crate) const MAX_CHILDREN: usize = 8;
const MAX_CHECKS: usize = 8;
const MAX_PROSE_BYTES: usize = 2048;
const MAX_SHORT_PROSE_BYTES: usize = 512;
const MAX_TITLE_BYTES: usize = 120;

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Decision {
    Single {
        #[serde(deserialize_with = "deserialize_object")]
        specification: Specification,
    },
    Split {
        #[serde(deserialize_with = "deserialize_object")]
        specification: Specification,
        #[serde(deserialize_with = "deserialize_children")]
        children: Vec<Child>,
    },
    Clarification {
        reason: String,
    },
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Specification {
    pub(crate) goal: String,
    pub(crate) approach: String,
    pub(crate) acceptance_checks: Vec<String>,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Child {
    pub(crate) title: String,
    pub(crate) goal: String,
    pub(crate) acceptance_checks: Vec<String>,
    /// One-based positions of earlier children in this decision, not card IDs.
    #[serde(default)]
    pub(crate) depends_on: Vec<usize>,
}

// Only static messages may reach the board. Never include model prose.
macro_rules! validate_text {
    ($value:expr, $limit:expr, $field:literal) => {{
        let text: &str = $value;
        if text.len() > $limit {
            Err(concat!($field, " exceeds the byte limit."))
        } else if text.trim().is_empty() {
            Err(concat!($field, " is blank."))
        } else if text
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\n' | '\r'))
        {
            Err(concat!($field, " contains a control character."))
        } else {
            Ok(())
        }
    }};
}

impl Decision {
    /// Constrain generation, but still enforce byte limits, sensitive text
    /// checks and dependency ordering on the returned decision.
    pub(super) fn schema() -> serde_json::Value {
        use serde_json::json;
        // JSON Schema counts code points. One code point can take four UTF-8 bytes.
        let text = |bytes: usize| json!({"type":"string","minLength":1,"maxLength":bytes / 4});
        let prose = text(MAX_PROSE_BYTES);
        let short = text(MAX_SHORT_PROSE_BYTES);
        let checks = json!({"type":"array","items":short,"minItems":1,"maxItems":MAX_CHECKS});
        let spec = json!({"type":"object","additionalProperties":false,
            "required":["goal","approach","acceptance_checks"],
            "properties":{"goal":prose,"approach":prose,"acceptance_checks":checks}});
        let child = json!({"type":"object","additionalProperties":false,
            "required":["title","goal","acceptance_checks","depends_on"],
            "properties":{"title":text(MAX_TITLE_BYTES),
                "goal":prose,"acceptance_checks":checks,
                "depends_on":{"type":"array","maxItems":MAX_CHILDREN-1,
                    "items":{"type":"integer","minimum":1,"maximum":MAX_CHILDREN-1}}}});
        json!({"anyOf":[
            {"type":"object","additionalProperties":false,"required":["kind","specification"],
             "properties":{"kind":{"const":"single"},"specification":spec}},
            {"type":"object","additionalProperties":false,"required":["kind","specification","children"],
             "properties":{"kind":{"const":"split"},"specification":spec,
                "children":{"type":"array","minItems":2,"maxItems":MAX_CHILDREN,"items":child}}},
            {"type":"object","additionalProperties":false,"required":["kind","reason"],
             "properties":{"kind":{"const":"clarification"},"reason":short}}
        ]})
    }

    /// Accept only one bounded JSON decision. The result contains prose and local
    /// dependencies, never tool settings, approvals, or existing card IDs.
    pub(crate) fn parse(text: &str) -> Result<Self, &'static str> {
        if text.len() > MAX_OUTPUT_BYTES {
            return Err("Triage decision exceeds the byte limit.");
        }
        let Object(decision): Object<Self> =
            serde_json::from_str(text).map_err(|_| "Invalid triage decision JSON.")?;
        decision.validate()?;
        Ok(decision)
    }

    /// Recheck content before applying a decision assembled by an internal caller.
    pub(crate) fn validate(&self) -> Result<(), &'static str> {
        match self {
            Self::Single { specification } => specification.validate(),
            Self::Split {
                specification,
                children,
            } => {
                specification.validate()?;
                if !(2..=MAX_CHILDREN).contains(&children.len()) {
                    return Err("A split must have 2 to 8 children.");
                }
                let mut titles = HashSet::new();
                for (earlier_count, child) in children.iter().enumerate() {
                    validate_text!(&child.title, MAX_TITLE_BYTES, "Child title")?;
                    validate_text!(&child.goal, MAX_PROSE_BYTES, "Child goal")?;
                    validate_checks(&child.acceptance_checks)?;
                    let title = child
                        .title
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase();
                    if !titles.insert(title) {
                        return Err("Split child titles must be distinct.");
                    }
                    let mut seen = [false; MAX_CHILDREN];
                    for &step in &child.depends_on {
                        if !(1..=earlier_count).contains(&step) || seen[step - 1] {
                            return Err("Split dependencies must name distinct earlier children.");
                        }
                        seen[step - 1] = true;
                    }
                }
                Ok(())
            }
            Self::Clarification { reason } => {
                validate_text!(reason, MAX_SHORT_PROSE_BYTES, "Clarification reason")
            }
        }
    }
}

impl Specification {
    fn validate(&self) -> Result<(), &'static str> {
        validate_text!(&self.goal, MAX_PROSE_BYTES, "Goal")?;
        validate_text!(&self.approach, MAX_PROSE_BYTES, "Approach")?;
        validate_checks(&self.acceptance_checks)
    }
}

fn validate_checks(checks: &[String]) -> Result<(), &'static str> {
    if !(1..=MAX_CHECKS).contains(&checks.len()) {
        return Err("Provide 1 to 8 acceptance checks.");
    }
    checks
        .iter()
        .try_for_each(|check| validate_text!(check, MAX_SHORT_PROSE_BYTES, "Acceptance check"))
}

// Derived Serde structs (and tagged variants) can accept positional arrays.
// Require an object before passing its fields to the derived deserializer.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor<T>(PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for ObjectVisitor<T> {
            type Value = Object<T>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
                T::deserialize(MapAccessDeserializer::new(map)).map(Object)
            }
        }

        deserializer.deserialize_map(ObjectVisitor(PhantomData))
    }
}

fn deserialize_object<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<T, D::Error> {
    Object::deserialize(deserializer).map(|Object(value)| value)
}

fn deserialize_children<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<Child>, D::Error> {
    Vec::<Object<Child>>::deserialize(deserializer)
        .map(|children| children.into_iter().map(|Object(child)| child).collect())
}

#[cfg(test)]
mod tests {
    use super::Decision;
    use serde_json::{json, Value};

    const SINGLE: &str = r#"{"kind":"single","specification":{"goal":"Show the total","approach":"Sum the rows","acceptance_checks":["Empty rows produce zero"]}}"#;

    #[test]
    fn triage_prose_errors_name_the_field_without_echoing_it() {
        let mut d = split_fixture();
        d["children"][0]["title"] = json!("🦀".repeat(31));
        assert_eq!(
            Decision::parse(&d.to_string()).unwrap_err(),
            "Child title exceeds the byte limit."
        );
        d["children"][0]["title"] = json!(" \t");
        assert_eq!(
            Decision::parse(&d.to_string()).unwrap_err(),
            "Child title is blank."
        );
        d["specification"]["approach"] = json!("private\u{0001}");
        assert_eq!(
            Decision::parse(&d.to_string()).unwrap_err(),
            "Approach contains a control character."
        );
    }

    #[test]
    fn triage_prose_schema_fits_utf8_byte_limits() {
        let schema = Decision::schema();
        let child = &schema["anyOf"][1]["properties"]["children"]["items"]["properties"];
        for (field, limit) in [
            (&child["title"], 120),
            (&child["goal"], 2048),
            (&child["acceptance_checks"]["items"], 512),
        ] {
            assert!(field["maxLength"].as_u64().unwrap() * 4 <= limit);
        }
    }

    #[test]
    fn accepts_a_single_specification_object_but_not_a_positional_array() {
        let Decision::Single { specification } = Decision::parse(SINGLE).unwrap() else {
            panic!("expected a single specification");
        };
        assert_eq!(specification.goal, "Show the total");
        assert_eq!(specification.approach, "Sum the rows");
        assert_eq!(specification.acceptance_checks, ["Empty rows produce zero"]);
        assert!(Decision::parse(
            r#"{"kind":"single","specification":["Show the total","Sum the rows",["Empty rows produce zero"]]}"#
        )
        .is_err());
    }

    fn split_fixture() -> Value {
        let mut decision = serde_json::from_str::<Value>(SINGLE).unwrap();
        decision["kind"] = json!("split");
        decision["children"] = json!([
            {"title":"Read rows","goal":"Accept rows","acceptance_checks":["Accept zero rows"]},
            {"title":"Sum rows","goal":"Calculate the total","acceptance_checks":["Sum two rows"],"depends_on":[1]}
        ]);
        decision
    }

    #[test]
    fn accepts_a_split_with_earlier_one_based_references() {
        let Decision::Split {
            specification,
            children,
        } = Decision::parse(&split_fixture().to_string()).unwrap()
        else {
            panic!("expected a split");
        };
        assert_eq!(specification.goal, "Show the total");
        assert_eq!(children[0].title, "Read rows");
        assert!(children[0].depends_on.is_empty());
        assert_eq!(children[1].depends_on, [1]);
    }

    #[test]
    fn rejects_nonlocal_duplicate_and_noninteger_references() {
        for invalid in [
            json!([0]),
            json!([2]),
            json!([3]),
            json!([-1]),
            json!([1.0]),
            json!([1, 1]),
            json!(["1"]),
            json!(["existing-card"]),
            json!(null),
        ] {
            let mut decision = split_fixture();
            decision["children"][1]["depends_on"] = invalid;
            assert!(
                Decision::parse(&decision.to_string()).is_err(),
                "{decision}"
            );
        }
        let mut decision = split_fixture();
        decision["children"][0]["depends_on"] = json!([2]);
        assert!(Decision::parse(&decision.to_string()).is_err());
    }

    #[test]
    fn rejects_redundant_children_and_bounds_the_split_size() {
        let mut decision = split_fixture();
        decision["children"][1]["title"] = json!("  read\tROWS ");
        assert!(Decision::parse(&decision.to_string()).is_err());
        for count in [0, 1, 8, 9] {
            decision["children"] = json!((1..=count)
                .map(|index| json!({
                    "title": format!("Step {index}"),
                    "goal": "Count the rows",
                    "acceptance_checks": ["Report the count"]
                }))
                .collect::<Vec<_>>());
            assert_eq!(Decision::parse(&decision.to_string()).is_ok(), count == 8);
        }
    }

    #[test]
    fn rejects_positional_values_extra_fields_and_duplicate_keys() {
        for invalid in [
            r#"["clarification","Which target?"]"#,
            r#"{"kind":"clarification","reason":"Which target?","kind":"single"}"#,
            r#"{"kind":"clarification","reason":"Which target?","reason":"What version?"}"#,
            r#"{"kind":"clarification","reason":"Which target?","provider":"custom"}"#,
            r#"{"kind":"clarification","reason":42}"#,
            r#"{"kind":"clarification"}"#,
            r#"{"kind":"other","reason":"Which target?"}"#,
            r#"{"kind":2,"reason":"Which target?"}"#,
            r#"{"reason":"Which target?"}"#,
            r#"{"kind":"single","specification":{"goal":"Count rows","approach":"Sum","acceptance_checks":["Sum empty rows"],"tool":"exec"}}"#,
            r#"{"kind":"single","specification":{"goal":"Count rows","goal":"Replace","approach":"Sum","acceptance_checks":["Sum empty rows"]}}"#,
            r#"{"kind":"single","specification":{"goal":"Count rows","acceptance_checks":["Sum empty rows"]}}"#,
            r#"{"kind":"single","specification":{"goal":"Count rows","approach":"Sum","acceptance_checks":[true]}}"#,
        ] {
            assert!(Decision::parse(invalid).is_err(), "{invalid}");
        }
        for invalid in [
            json!(["Read rows", "Accept rows", ["Accept zero rows"], []]),
            json!({"title":"Read rows","goal":"Accept rows","acceptance_checks":["Accept zero rows"],"agent":"override"}),
            json!({"title":"Read rows","goal":"Accept rows","acceptance_checks":["Accept zero rows"],"card_id":"existing"}),
        ] {
            let mut decision = split_fixture();
            decision["children"][0] = invalid;
            assert!(
                Decision::parse(&decision.to_string()).is_err(),
                "{decision}"
            );
        }
    }

    #[test]
    fn bounds_checks_and_each_prose_field() {
        let mut decision = split_fixture();
        for (field, bytes) in [("goal", 2048), ("approach", 2048)] {
            decision["specification"][field] = json!("x".repeat(bytes));
            assert!(Decision::parse(&decision.to_string()).is_ok());
            decision["specification"][field] = json!("x".repeat(bytes + 1));
            assert!(Decision::parse(&decision.to_string()).is_err());
            decision["specification"][field] = json!("x");
        }
        for (count, bytes, accepted) in [
            (1, 512, true),
            (8, 1, true),
            (0, 1, false),
            (9, 1, false),
            (1, 513, false),
            (1, 0, false),
        ] {
            decision["children"][0]["acceptance_checks"] = json!(vec!["x".repeat(bytes); count]);
            assert_eq!(Decision::parse(&decision.to_string()).is_ok(), accepted);
        }
        decision["children"][0]["acceptance_checks"] = json!(["Accept zero rows"]);
        decision["children"][0]["title"] = json!("x".repeat(120));
        assert!(Decision::parse(&decision.to_string()).is_ok());
        decision["children"][0]["title"] = json!("x".repeat(121));
        assert!(Decision::parse(&decision.to_string()).is_err());
    }

    #[test]
    fn accepts_normal_prose_whitespace_but_not_blank_or_control_text() {
        let input = r#"{"kind":"clarification","reason":"Which target?\r\n\tIdentify the operating system."}"#;
        assert_eq!(
            Decision::parse(input),
            Ok(Decision::Clarification {
                reason: "Which target?\r\n\tIdentify the operating system.".into(),
            })
        );
        for reason in ["", " \n\t ", "ask\0now", "ask\u{000b}now", "ask\u{0085}now"] {
            let decision = json!({"kind":"clarification","reason":reason});
            assert!(Decision::parse(&decision.to_string()).is_err());
        }
        for count in [256, 257] {
            let decision = json!({"kind":"clarification","reason":"é".repeat(count)});
            assert_eq!(Decision::parse(&decision.to_string()).is_ok(), count == 256);
        }
    }

    #[test]
    fn bounds_the_raw_json_before_parsing_and_rejects_wrappers() {
        let mut decision = format!("{SINGLE:32768}");
        assert!(Decision::parse(&decision).is_ok());
        decision.push(' ');
        assert!(Decision::parse(&decision).is_err());
        assert!(Decision::parse(&format!("```json\n{SINGLE}\n```")).is_err());
        assert!(Decision::parse(&format!("{SINGLE}{{}}")).is_err());
    }
}
