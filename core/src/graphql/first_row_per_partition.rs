use std::fmt::Write;

use super::order_by::SortOrder;

#[derive(Clone, Copy, Debug)]
pub struct FirstRowPerPartition<'a> {
    pub select_columns: &'a str,
    pub table_from: &'a str,
    pub ranked_on: Option<&'a str>,
    pub keys_from: &'a str,
    pub keys_where: Option<&'a str>,
    pub key_expr: &'a str,
    pub partition_by: &'a str,
    pub id_column: &'a str,
    pub order_by: &'a [(&'a str, SortOrder)],
    pub where_clause: Option<&'a str>,
}

impl FirstRowPerPartition<'_> {
    #[must_use]
    pub fn to_sql(&self) -> String {
        self.build_sql(None)
    }

    #[must_use]
    pub fn to_sql_with_descending_key(&self, key: &str) -> String {
        self.build_sql(Some(key))
    }

    fn build_sql(&self, descending_key: Option<&str>) -> String {
        let ranked = self.ranked_on.unwrap_or(self.table_from);
        let mut predicate = format!("{} = {}", self.partition_by, self.key_expr);
        if let Some(where_clause) = self.where_clause {
            assert!(write!(predicate, " AND ({where_clause})").is_ok());
        }
        let mut sql = format!(
            "SELECT {} FROM (SELECT (SELECT {} FROM {ranked} WHERE {predicate}",
            self.select_columns, self.id_column
        );
        if let Some(key) = descending_key {
            assert!(write!(
                sql,
                " AND {key} = (SELECT {key} FROM {ranked} WHERE {predicate} ORDER BY {key} DESC LIMIT 1)"
            ).is_ok());
        }
        sql.push_str(" ORDER BY ");
        if descending_key.is_none() {
            for (column, direction) in self.order_by {
                assert!(write!(sql, "{column} {}, ", direction.as_sql()).is_ok());
            }
        }
        assert!(
            write!(
                sql,
                "{} ASC LIMIT 1) AS first_id FROM {}",
                self.id_column, self.keys_from
            )
            .is_ok()
        );
        if let Some(keys_where) = self.keys_where {
            assert!(write!(sql, " WHERE {keys_where}").is_ok());
        }
        assert!(
            write!(
                sql,
                ") AS first_rows INNER JOIN {} ON first_rows.first_id = {}",
                self.table_from, self.id_column
            )
            .is_ok()
        );
        sql
    }
}
