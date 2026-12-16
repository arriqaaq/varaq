//! `ALTER TABLE`. Renames touch only the schema entry: rows are filed under the table's id and
//! hold their values by position. Adding or dropping a column rewrites every row.

use {
    crate::{VaraqStorage, core::Result, core::encode_row, error::StorageError, keys},
    gluesql_core::{
        ast::{ColumnDef, Expr, Function},
        data::Value,
        store::AlterTableError,
    },
};

impl VaraqStorage<'_> {
    pub(crate) fn rename_table(&mut self, table_name: &str, new_table_name: &str) -> Result<()> {
        let entry = self
            .table(table_name)?
            .ok_or_else(|| AlterTableError::TableNotFound(table_name.to_owned()))?;
        // GlueSQL does not check the new name; taking it would orphan the other table's rows.
        if self.table(new_table_name)?.is_some() {
            return Err(StorageError::TableExists(new_table_name.to_owned()));
        }
        let mut schema = entry.schema.clone();
        new_table_name.clone_into(&mut schema.table_name);
        self.writer()?.remove(&keys::schema(table_name))?;
        self.put_table(entry.id, &schema)
    }

    pub(crate) fn rename_table_column(
        &mut self,
        table_name: &str,
        old_name: &str,
        new_name: &str,
    ) -> Result<()> {
        let entry = self
            .table(table_name)?
            .ok_or_else(|| AlterTableError::TableNotFound(table_name.to_owned()))?;
        let mut schema = entry.schema.clone();
        let columns = schema
            .column_defs
            .as_mut()
            .ok_or_else(|| AlterTableError::SchemalessTableFound(table_name.to_owned()))?;
        if columns.iter().any(|column| column.name == new_name) {
            return Err(AlterTableError::AlreadyExistingColumn(new_name.to_owned()).into());
        }
        let column = columns
            .iter_mut()
            .find(|column| column.name == old_name)
            .ok_or(AlterTableError::RenamingColumnNotFound)?;
        new_name.clone_into(&mut column.name);
        for index in &mut schema.indexes {
            rename_in_expr(&mut index.expr, old_name, new_name)?;
        }
        self.put_table(entry.id, &schema)
    }

    pub(crate) fn add_table_column(
        &mut self,
        table_name: &str,
        column: &ColumnDef,
        default: &Value,
    ) -> Result<()> {
        let entry = self
            .table(table_name)?
            .ok_or_else(|| AlterTableError::TableNotFound(table_name.to_owned()))?;
        let mut schema = entry.schema.clone();
        let columns = schema
            .column_defs
            .as_mut()
            .ok_or_else(|| AlterTableError::SchemalessTableFound(table_name.to_owned()))?;
        if columns.iter().any(|existing| existing.name == column.name) {
            return Err(AlterTableError::AlreadyExistingColumn(column.name.clone()).into());
        }
        columns.push(column.clone());
        self.rewrite_rows(entry.id, |row| {
            row.push(default.clone());
            Ok(())
        })?;
        self.put_table(entry.id, &schema)
    }

    pub(crate) fn drop_table_column(
        &mut self,
        table_name: &str,
        column_name: &str,
        if_exists: bool,
    ) -> Result<()> {
        let entry = self
            .table(table_name)?
            .ok_or_else(|| AlterTableError::TableNotFound(table_name.to_owned()))?;
        let mut schema = entry.schema.clone();
        let columns = schema
            .column_defs
            .as_mut()
            .ok_or_else(|| AlterTableError::SchemalessTableFound(table_name.to_owned()))?;
        let Some(position) = columns.iter().position(|column| column.name == column_name) else {
            if if_exists {
                return Ok(());
            }
            return Err(AlterTableError::DroppingColumnNotFound(column_name.to_owned()).into());
        };
        columns.remove(position);
        self.rewrite_rows(entry.id, |row| {
            if position >= row.len() {
                return Err(StorageError::Corrupt("row shorter than its schema"));
            }
            row.remove(position);
            Ok(())
        })?;
        self.put_table(entry.id, &schema)
    }

    fn rewrite_rows(
        &mut self,
        table: u32,
        mut change: impl FnMut(&mut Vec<Value>) -> Result<()>,
    ) -> Result<()> {
        let rows = self.rows_of(table)?;
        let tx = self.writer()?;
        for (stored_key, (key, mut row)) in rows {
            change(&mut row)?;
            tx.insert(&stored_key, &encode_row(&key, &row)?)?;
        }
        Ok(())
    }
}

/// Renames a column where an index expression names it. Refuses expressions it cannot follow.
fn rename_in_expr(expr: &mut Expr, old_name: &str, new_name: &str) -> Result<()> {
    let unsupported = || {
        StorageError::Glue(gluesql_core::error::Error::StorageMsg(
            "cannot rename a column used by this index expression".to_owned(),
        ))
    };
    match expr {
        Expr::Identifier(name) if name == old_name => new_name.clone_into(name),
        Expr::Identifier(_) | Expr::Literal(_) | Expr::TypedString { .. } => {}
        Expr::Nested(inner) | Expr::UnaryOp { expr: inner, .. } => {
            rename_in_expr(inner, old_name, new_name)?;
        }
        Expr::BinaryOp { left, right, .. } => {
            rename_in_expr(left, old_name, new_name)?;
            rename_in_expr(right, old_name, new_name)?;
        }
        Expr::Function(function) => match function.as_mut() {
            Function::Cast { expr: inner, .. } => rename_in_expr(inner, old_name, new_name)?,
            _ => return Err(unsupported()),
        },
        _ => return Err(unsupported()),
    }
    Ok(())
}
