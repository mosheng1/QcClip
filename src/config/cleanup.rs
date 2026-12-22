use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub all_history: bool,
    pub match_all: bool,
    pub conditions: Vec<Condition>,
    pub keep_pinned: bool,
    pub keep_favorites: bool,
    pub keep_tagged: bool,
    #[serde(default)]
    pub keep_noted: bool,
    pub show_in_menu: bool,
}

impl Default for Rule {
    fn default() -> Self {
        Self {
            id: uuid::Uuid::new_v4().to_string(),
            name: String::new(),
            all_history: false,
            match_all: true,
            conditions: vec![Condition::new(Field::Kind)],
            keep_pinned: true,
            keep_favorites: true,
            keep_tagged: false,
            keep_noted: false,
            show_in_menu: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Field {
    Kind,
    Time,
    Text,
    Note,
    Source,
    Pastes,
    Tag,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Op {
    In,
    NotIn,
    Untagged,
    IsEmpty,
    IsNotEmpty,
    Older,
    Recent,
    Contains,
    Excludes,
    Equal,
    Starts,
    Ends,
    Regex,
    Greater,
    Less,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Unit {
    Minutes,
    Hours,
    Days,
}

impl Op {
    pub fn needs_value(self) -> bool {
        !matches!(self, Self::Untagged | Self::IsEmpty | Self::IsNotEmpty)
    }
}

impl Field {
    pub fn operators(self) -> &'static [Op] {
        use Op::*;
        match self {
            Self::Kind | Self::Source => &[In, NotIn],
            Self::Tag => &[In, NotIn, Untagged],
            Self::Time => &[Older, Recent],
            Self::Text => &[Contains, Excludes, Equal, Starts, Ends, Regex],
            Self::Note => &[
                Contains, Excludes, Equal, Starts, Ends, Regex, IsEmpty, IsNotEmpty,
            ],
            Self::Pastes => &[Equal, Greater, Less],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Condition {
    pub field: Field,
    pub op: Op,
    pub values: Vec<String>,
    pub unit: Unit,
    pub ignore_case: bool,
}

impl Condition {
    pub fn new(field: Field) -> Self {
        Self {
            field,
            op: field.operators()[0],
            values: match field {
                Field::Time => vec!["7".into()],
                Field::Pastes => vec!["0".into()],
                Field::Text | Field::Note => vec![String::new()],
                _ => vec![],
            },
            unit: Unit::Days,
            ignore_case: false,
        }
    }

    pub fn matcher(&self) -> Result<regex::Regex, regex::Error> {
        let value = &self.values[0];
        let pattern = match self.op {
            Op::Regex => value.to_owned(),
            Op::Equal => format!(r"\A{}\z", regex::escape(value)),
            Op::Starts => format!(r"\A{}", regex::escape(value)),
            Op::Ends => format!(r"{}\z", regex::escape(value)),
            _ => regex::escape(value),
        };
        regex::RegexBuilder::new(&pattern)
            .case_insensitive(self.ignore_case)
            .build()
    }

    pub fn valid(&self) -> bool {
        if !self.field.operators().contains(&self.op) {
            return false;
        }
        if !self.op.needs_value() {
            return true;
        }
        if self.values.is_empty() || self.values.iter().any(String::is_empty) {
            return false;
        }
        let single = self.values.len() == 1;
        match self.field {
            Field::Kind => self
                .values
                .iter()
                .all(|v| matches!(v.as_str(), "text" | "image" | "link" | "file_list")),
            Field::Tag | Field::Source => self.values.iter().all(|v| !v.trim().is_empty()),
            Field::Time | Field::Pastes => {
                single
                    && self.values[0]
                        .parse::<u32>()
                        .is_ok_and(|n| self.field == Field::Pastes || n > 0)
            }
            Field::Text | Field::Note => single && self.matcher().is_ok(),
        }
    }
}

const KEEP_PINNED: &str = "builtin.keepPinned";
const CLEAR_ALL: &str = "builtin.clearAll";

pub fn builtins() -> [Rule; 2] {
    [
        (KEEP_PINNED, "cleanup.history_keep_pinned", true),
        (CLEAR_ALL, "cleanup.history_all", false),
    ]
    .map(|(id, name, keep_pinned)| Rule {
        id: id.into(),
        name: name.into(),
        all_history: true,
        match_all: true,
        conditions: Vec::new(),
        keep_pinned,
        keep_favorites: false,
        keep_tagged: false,
        keep_noted: false,
        show_in_menu: true,
    })
}

pub fn ensure_builtins(rules: &mut Vec<Rule>) {
    // 内置规则只保留用户设置的顺序和菜单可见性。
    for mut builtin in builtins() {
        let mut found = false;
        rules.retain_mut(|rule| {
            if rule.id != builtin.id {
                return true;
            }
            if found {
                return false;
            }
            found = true;
            builtin.show_in_menu = rule.show_in_menu;
            *rule = builtin.clone();
            true
        });
        if !found {
            rules.push(builtin);
        }
    }
}

impl Rule {
    pub fn is_builtin(&self) -> bool {
        matches!(self.id.as_str(), KEEP_PINNED | CLEAR_ALL)
    }

    pub fn display_name(&self, translator: &crate::i18n::Translator) -> String {
        if self.is_builtin() {
            translator.translate(&self.name)
        } else {
            self.name.clone()
        }
    }

    pub fn valid(&self) -> bool {
        !self.id.is_empty()
            && !self.name.trim().is_empty()
            && self.all_history == self.conditions.is_empty()
            && self.conditions.iter().all(Condition::valid)
    }
}
