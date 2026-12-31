/// Module: emit
///
/// Serialise a `Statement` back to SQL using the standard `Display` impl.
/// All quote-style and AST fixes are done by the earlier transform modules;
/// what is left here is the apostrophe inside a text value, which `Display`
/// does not print faithfully.
use sqlparser::ast::{Statement, Value, VisitMut, VisitorMut};
use std::ops::ControlFlow;

/// Writes each apostrophe of a text value as two.
///
/// The parser unescapes a value (`'it''s'` is held as `it's`), but sqlparser's
/// `Display` cannot tell an unescaped value from an escaped one: it takes two
/// apostrophes in a row, and one after a backslash, for already escaped. So
/// `'a''''b'` came out one apostrophe short, and `'a\''b'` came out as
/// `'a\'b'`, which ends the literal at the backslash and leaves the rest of the
/// text to be read as SQL. Doubled beforehand, every apostrophe is one of a
/// pair, and `Display` passes a pair through as it is.
struct EscapeApostrophes;

impl VisitorMut for EscapeApostrophes {
    type Break = ();

    fn pre_visit_value(&mut self, value: &mut Value) -> ControlFlow<()> {
        if let Value::SingleQuotedString(s) = value {
            if s.contains('\'') {
                *s = s.replace('\'', "''");
            }
        }
        ControlFlow::Continue(())
    }
}

/// Convert an AST `Statement` back to a SQL string. The statement's text
/// values are left escaped: it is printed once, as the last step.
pub fn emit(stmt: &mut Statement) -> String {
    let _ = stmt.visit(&mut EscapeApostrophes);
    stmt.to_string()
}

// ─── Integration tests ────────────────────────────────────────────────────────

#[cfg(test)]
#[allow(non_snake_case)]
mod tests {
    use crate::translate;

    #[test]
    fn subset_core__emit_select_with_placeholder() {
        let r = translate("SELECT id, title FROM metadata_items WHERE id = ?").unwrap();
        assert!(r.sql.contains("$1"));
        assert!(!r.sql.contains('?'));
        assert!(!r.sql.contains('`'));
    }

    #[test]
    fn subset_core__emit_insert_or_replace_full_pipeline() {
        let r = translate("INSERT OR REPLACE INTO settings(id, value) VALUES(?, ?)").unwrap();
        assert!(r.sql.to_uppercase().contains("ON CONFLICT"));
        assert!(r.sql.contains("$1") && r.sql.contains("$2"));
    }

    #[test]
    fn compat_backticks__emit_backticks_become_doublequotes() {
        let r = translate("SELECT `id`, `name` FROM `metadata_items`").unwrap();
        assert!(!r.sql.contains('`'));
        assert!(r.sql.contains('"'));
    }

    #[test]
    fn subset_ddl_lite__emit_create_table_if_not_exists() {
        let r = translate("CREATE TABLE foo (id INTEGER, name TEXT)").unwrap();
        assert!(r.sql.to_uppercase().contains("IF NOT EXISTS"));
    }

    #[test]
    fn subset_core__emit_ifnull_to_coalesce_pipeline() {
        let r = translate(
            "SELECT m.id, IFNULL(m.rating, 0) as rating FROM metadata_items m \
             WHERE m.library_section_id = :lib_id AND m.metadata_type = :type",
        )
        .unwrap();
        assert!(r.sql.to_uppercase().contains("COALESCE"));
        assert!(!r.sql.to_uppercase().contains("IFNULL"));
        assert!(r.sql.contains("$1") && r.sql.contains("$2"));
        assert_eq!(r.param_names.len(), 2);
        assert_eq!(r.param_names[0], Some("lib_id".to_string()));
        assert_eq!(r.param_names[1], Some("type".to_string()));
    }
}
