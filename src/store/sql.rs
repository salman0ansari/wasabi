//! Running SQL without parsing it again each time. rusqlite's own `execute`
//! and `query_row` prepare a statement and throw it away, which for the short
//! statements here takes longer than running them, and an import runs several
//! for every message.
use rusqlite::{Connection, Params, Result, Row};

pub(super) trait Sql {
    /// Run a statement, and say how many rows it changed.
    fn run(&self, sql: &str, params: impl Params) -> Result<usize>;

    /// Read the first row of a query.
    fn one<T>(
        &self,
        sql: &str,
        params: impl Params,
        read: impl FnOnce(&Row<'_>) -> Result<T>,
    ) -> Result<T>;
}

impl Sql for Connection {
    fn run(&self, sql: &str, params: impl Params) -> Result<usize> {
        self.prepare_cached(sql)?.execute(params)
    }

    fn one<T>(
        &self,
        sql: &str,
        params: impl Params,
        read: impl FnOnce(&Row<'_>) -> Result<T>,
    ) -> Result<T> {
        self.prepare_cached(sql)?.query_row(params, read)
    }
}
