//! The closed sets of memory types, sources, and confidence levels.
//!
//! Rows and wire formats keep these values as text, so a store written by
//! another release still loads. The value parsers, save validation, and trust
//! weights take their values from these enums; a test keeps the schema's CHECK
//! constraints in step with them.

use anyhow::Result;

use crate::error;

macro_rules! vocabulary {
    (
        $(#[$meta:meta])*
        $name:ident($label:literal) { $($variant:ident => $text:literal),+ $(,)? }
    ) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            /// Every value, in the order the schema lists them.
            pub const ALL: &'static [Self] = &[$(Self::$variant),+];

            /// The stored and wire spelling.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }

            /// The value a stored or wire spelling names, if any.
            pub fn parse(value: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|item| item.as_str() == value)
            }

            /// Every spelling, in schema order.
            pub fn names() -> impl Iterator<Item = &'static str> {
                Self::ALL.iter().map(|item| item.as_str())
            }

            /// The value `value` names, or a usage error that lists the
            /// accepted spellings.
            pub fn require(value: &str) -> Result<Self> {
                Self::parse(value).ok_or_else(|| {
                    error::usage(format!(
                        "invalid {} '{value}'; expected one of: {}",
                        $label,
                        Self::names().collect::<Vec<_>>().join(", ")
                    ))
                })
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(self.as_str())
            }
        }
    };
}

vocabulary!(
    /// What kind of knowledge a memory records.
    MemoryType("memory type") {
        User => "user",
        Feedback => "feedback",
        Project => "project",
        Reference => "reference",
        Preference => "preference",
        Workflow => "workflow",
    }
);

vocabulary!(
    /// Who wrote a memory, which sets how far it is trusted.
    Source("memory source") {
        Manual => "manual",
        Agent => "agent",
        DailyRetro => "daily_retro",
        WeeklyRetro => "weekly_retro",
    }
);

vocabulary!(
    /// How sure the writer was of a memory.
    Confidence("confidence") {
        High => "high",
        Medium => "medium",
        Low => "low",
    }
);

#[cfg(test)]
mod tests {
    use super::*;

    /// Every `CREATE TABLE` body for a memories table in `sql`. Other tables
    /// reuse the column names with other meanings: a semantic edge's
    /// `confidence` is its evidence class.
    fn memory_tables(sql: &str) -> Vec<&str> {
        sql.split("CREATE TABLE")
            .skip(1)
            .filter(|definition| {
                definition
                    .trim_start()
                    .trim_start_matches("IF NOT EXISTS")
                    .trim_start()
                    .starts_with("memories")
            })
            .collect()
    }

    /// The `CHECK (<column> IN (...))` value list for `column` in `table`.
    fn check_list<'a>(table: &'a str, column: &str) -> Option<Vec<&'a str>> {
        let needle = format!("CHECK ({column} IN (");
        let rest = &table[table.find(&needle)? + needle.len()..];
        Some(
            rest[..rest.find(')')?]
                .split(',')
                .map(|item| item.trim().trim_matches('\''))
                .collect(),
        )
    }

    #[test]
    fn memory_tables_check_exactly_the_enum_values() {
        let columns = [
            ("type", MemoryType::names().collect::<Vec<_>>()),
            ("source", Source::names().collect()),
            ("confidence", Confidence::names().collect()),
        ];
        for sql in [
            include_str!("../../../schema/memory-schema.sql"),
            include_str!("db/migration.rs"),
        ] {
            let tables = memory_tables(sql);
            assert!(!tables.is_empty(), "no memories table definition");
            for table in tables {
                for (column, names) in &columns {
                    assert_eq!(
                        check_list(table, column).as_ref(),
                        Some(names),
                        "CHECK list for {column}"
                    );
                }
            }
        }
    }

    #[test]
    fn spellings_round_trip_and_unknown_values_are_usage_errors() {
        for source in Source::ALL {
            assert_eq!(Source::parse(source.as_str()), Some(*source));
            assert_eq!(source.to_string(), source.as_str());
        }
        assert_eq!(
            MemoryType::require("workflow").unwrap(),
            MemoryType::Workflow
        );
        let error = Confidence::require("certain").unwrap_err();
        assert_eq!(
            error.to_string(),
            "invalid confidence 'certain'; expected one of: high, medium, low"
        );
        assert_eq!(
            error
                .downcast_ref::<error::MnemarkError>()
                .map(|error| error.code()),
            Some(error::ErrorCode::Usage)
        );
    }
}
