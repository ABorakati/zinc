//! Shared types for advanced / saved searches and quick-search modes.
//!
//! Exact Rust port of `core/src/searches/types.ts`.

use serde::{Deserialize, Serialize};

use zn_base::error::{CoreError, CoreResult};

pub const MAX_CONDITIONS: usize = 50;
pub const MAX_VALUE_LEN: usize = 500;

pub const OPERATORS: &[&str] = &[
    "is",
    "isNot",
    "contains",
    "doesNotContain",
    "beginsWith",
    "isBefore",
    "isAfter",
    "isInTheLast",
    "isEmpty",
    "isNotEmpty",
    "isGreaterThan",
    "isLessThan",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Operator {
    #[serde(rename = "is")]
    Is,
    #[serde(rename = "isNot")]
    IsNot,
    #[serde(rename = "contains")]
    Contains,
    #[serde(rename = "doesNotContain")]
    DoesNotContain,
    #[serde(rename = "beginsWith")]
    BeginsWith,
    #[serde(rename = "isBefore")]
    IsBefore,
    #[serde(rename = "isAfter")]
    IsAfter,
    #[serde(rename = "isInTheLast")]
    IsInTheLast,
    #[serde(rename = "isEmpty")]
    IsEmpty,
    #[serde(rename = "isNotEmpty")]
    IsNotEmpty,
    #[serde(rename = "isGreaterThan")]
    IsGreaterThan,
    #[serde(rename = "isLessThan")]
    IsLessThan,
}

impl Operator {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Is => "is",
            Self::IsNot => "isNot",
            Self::Contains => "contains",
            Self::DoesNotContain => "doesNotContain",
            Self::BeginsWith => "beginsWith",
            Self::IsBefore => "isBefore",
            Self::IsAfter => "isAfter",
            Self::IsInTheLast => "isInTheLast",
            Self::IsEmpty => "isEmpty",
            Self::IsNotEmpty => "isNotEmpty",
            Self::IsGreaterThan => "isGreaterThan",
            Self::IsLessThan => "isLessThan",
        }
    }

    pub const fn is_valueless(self) -> bool {
        matches!(self, Self::IsEmpty | Self::IsNotEmpty)
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "is" => Some(Self::Is),
            "isNot" => Some(Self::IsNot),
            "contains" => Some(Self::Contains),
            "doesNotContain" => Some(Self::DoesNotContain),
            "beginsWith" => Some(Self::BeginsWith),
            "isBefore" => Some(Self::IsBefore),
            "isAfter" => Some(Self::IsAfter),
            "isInTheLast" => Some(Self::IsInTheLast),
            "isEmpty" => Some(Self::IsEmpty),
            "isNotEmpty" => Some(Self::IsNotEmpty),
            "isGreaterThan" => Some(Self::IsGreaterThan),
            "isLessThan" => Some(Self::IsLessThan),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchCondition {
    /// `title | creator | year | date | dateAdded | dateModified | publicationTitle | any schema field | itemType | tag | collection | note | attachmentFileType | fulltextContent | anyField | annotationType | annotationColor | annotationAuthor | attachmentStorageType | attachmentLastRead | annotationCount | attachmentCount | noteCount | tagCount`
    pub field: String,
    pub operator: Operator,
    /// `isInTheLast` takes `"<n> <days|weeks|months|years>"`; `collection` takes a collection key (or name).
    pub value: String,
}

/// Alias matching the redesigned advanced-search node terminology.
pub type Condition = SearchCondition;

/// A node inside a nested advanced-search boolean expression tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ConditionNode {
    Leaf(SearchCondition),
    Group(ConditionGroup),
}

fn default_match_all() -> bool {
    true
}

/// A boolean group (`AND` when `match_all == true`, `OR` otherwise) supporting arbitrary nesting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConditionGroup {
    #[serde(default = "default_match_all")]
    pub match_all: bool,
    #[serde(default)]
    pub children: Vec<ConditionNode>,
}

impl Default for ConditionGroup {
    fn default() -> Self {
        Self {
            match_all: true,
            children: Vec::new(),
        }
    }
}

impl ConditionGroup {
    pub fn all(children: Vec<ConditionNode>) -> Self {
        Self {
            match_all: true,
            children,
        }
    }

    pub fn any(children: Vec<ConditionNode>) -> Self {
        Self {
            match_all: false,
            children,
        }
    }

    pub fn from_conditions(match_all: bool, conditions: Vec<SearchCondition>) -> Self {
        Self {
            match_all,
            children: conditions.into_iter().map(ConditionNode::Leaf).collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.children.is_empty()
    }

    pub fn count_leaves(&self) -> usize {
        self.children
            .iter()
            .map(|child| match child {
                ConditionNode::Leaf(_) => 1,
                ConditionNode::Group(group) => group.count_leaves(),
            })
            .sum()
    }
}

/// Entity level returned by an advanced or saved search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SearchResultLevel {
    #[default]
    TopLevelItems,
    Attachments,
    Annotations,
    Notes,
}

impl SearchResultLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TopLevelItems => "topLevelItems",
            Self::Attachments => "attachments",
            Self::Annotations => "annotations",
            Self::Notes => "notes",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "topLevelItems" => Some(Self::TopLevelItems),
            "attachments" => Some(Self::Attachments),
            "annotations" => Some(Self::Annotations),
            "notes" => Some(Self::Notes),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MatchMode {
    #[default]
    All,
    Any,
}

impl MatchMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Any => "any",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchOptions {
    #[serde(rename = "match", default)]
    pub match_mode: MatchMode,
    /// A match on a child (note, attachment) also lists its parent, and conditions may be met by different members of a family.
    #[serde(default)]
    pub include_parents_and_children: bool,
    #[serde(default)]
    pub search_subcollections: bool,
    /// Only top-level items count as matches (children never lift their parent).
    #[serde(default)]
    pub top_level_only: bool,
    #[serde(default)]
    pub include_trash: bool,
}

pub const DEFAULT_OPTIONS: SearchOptions = SearchOptions {
    match_mode: MatchMode::All,
    include_parents_and_children: false,
    search_subcollections: false,
    top_level_only: false,
    include_trash: false,
};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SearchDefinition {
    #[serde(default)]
    pub conditions: Vec<SearchCondition>,
    #[serde(default)]
    pub options: SearchOptions,
}

/// Extended advanced-search definition supporting nested condition trees and result levels.
///
/// Flat `SearchDefinition` JSON payloads deserialize cleanly with `condition_tree: None` and
/// `result_level: SearchResultLevel::TopLevelItems`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSearchDef {
    #[serde(default)]
    pub conditions: Vec<SearchCondition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition_tree: Option<ConditionGroup>,
    #[serde(default)]
    pub options: SearchOptions,
    #[serde(default)]
    pub result_level: SearchResultLevel,
}

impl SavedSearchDef {
    /// Returns the explicit `condition_tree` when present, or wraps flat `conditions`
    /// using `options.match_mode`.
    pub fn effective_tree(&self) -> ConditionGroup {
        match &self.condition_tree {
            Some(tree) => tree.clone(),
            None => ConditionGroup::from_conditions(
                self.options.match_mode == MatchMode::All,
                self.conditions.clone(),
            ),
        }
    }
}

impl From<SearchDefinition> for SavedSearchDef {
    fn from(def: SearchDefinition) -> Self {
        Self {
            conditions: def.conditions,
            condition_tree: None,
            options: def.options,
            result_level: SearchResultLevel::TopLevelItems,
        }
    }
}

impl From<&SearchDefinition> for SavedSearchDef {
    fn from(def: &SearchDefinition) -> Self {
        Self {
            conditions: def.conditions.clone(),
            condition_tree: None,
            options: def.options,
            result_level: SearchResultLevel::TopLevelItems,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedSearch {
    pub key: String,
    pub name: String,
    pub conditions: Vec<SearchCondition>,
    pub options: SearchOptions,
    pub date_modified: String,
}

pub const QUICK_MODES: &[&str] = &["titleCreatorYear", "fields", "everything"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum QuickSearchMode {
    #[default]
    #[serde(rename = "titleCreatorYear")]
    TitleCreatorYear,
    #[serde(rename = "fields")]
    Fields,
    #[serde(rename = "everything")]
    Everything,
}

impl QuickSearchMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TitleCreatorYear => "titleCreatorYear",
            Self::Fields => "fields",
            Self::Everything => "everything",
        }
    }

    pub fn parse(s: &str) -> CoreResult<Self> {
        match s {
            "titleCreatorYear" => Ok(Self::TitleCreatorYear),
            "fields" => Ok(Self::Fields),
            "everything" => Ok(Self::Everything),
            _ => Err(CoreError::http(400, format!("invalid qmode: {s}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn serializes_options_with_match_key() {
        let json = serde_json::to_value(DEFAULT_OPTIONS).unwrap();
        assert_eq!(json["match"], "all");
        assert_eq!(json["includeParentsAndChildren"], false);
        assert_eq!(json["searchSubcollections"], false);
        assert_eq!(json["topLevelOnly"], false);
        assert_eq!(json["includeTrash"], false);

        let parsed: SearchOptions = serde_json::from_str(r#"{"match":"any","includeTrash":true}"#).unwrap();
        assert_eq!(parsed.match_mode, MatchMode::Any);
        assert!(parsed.include_trash);
        assert!(!parsed.top_level_only);
    }

    #[test]
    fn validates_operators_and_quick_modes() {
        for op in OPERATORS {
            let parsed = Operator::parse(op).unwrap();
            assert_eq!(parsed.as_str(), *op);
        }
        assert!(Operator::parse("nope").is_none());

        for mode in QUICK_MODES {
            let parsed = QuickSearchMode::parse(mode).unwrap();
            assert_eq!(parsed.as_str(), *mode);
        }
        assert!(QuickSearchMode::parse("bogus").is_err());
    }
}
