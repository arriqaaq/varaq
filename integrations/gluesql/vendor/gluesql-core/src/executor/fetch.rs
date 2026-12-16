use {
    super::{
        QueryError,
        context::{RowContext, StatementContext},
        evaluate::evaluate,
        filter::check_expr,
    },
    crate::{
        ast::{DataType, Expr, IndexOperator},
        data::{Key, Row, SCHEMALESS_DOC_COLUMN, Value},
        executor::Referencing,
        plan::{ExprPlan, IndexPredicatePlan, SchemaMap, TableAccessPlan},
        result::Result,
        store::{GStore, RowIter, ScanColumns},
    },
    serde::Serialize,
    std::{borrow::Cow, fmt::Debug, rc::Rc},
    thiserror::Error as ThisError,
};

pub type KeyedRows<'a> = Box<dyn Iterator<Item = Result<(Key, Row)>> + 'a>;

#[derive(ThisError, Serialize, Debug, PartialEq, Eq)]
pub enum FetchError {
    #[error("table not found: {0}")]
    TableNotFound(String),
}

/// The rows of `table_name` that `where_clause` accepts, read as `access` says.
pub fn fetch<'a, T: GStore>(
    storage: &'a T,
    stmt_context: StatementContext<'a>,
    table_name: &'a str,
    access: &'a TableAccessPlan,
    columns: Rc<[String]>,
    where_clause: Option<&'a ExprPlan>,
) -> Result<KeyedRows<'a>> {
    let rows = read(storage, stmt_context, table_name, access)?.filter_map(move |row| {
        let (key, values) = match row {
            Ok(row) => row,
            Err(error) => return Some(Err(error)),
        };
        let row = Row {
            columns: Rc::clone(&columns),
            values,
        };

        match where_clause {
            Some(expr) => {
                let context = RowContext::new(table_name, Cow::Borrowed(&row), None);
                let context = Rc::new(context);
                match check_expr(storage, stmt_context, Some(&context), None, expr) {
                    Ok(true) => Some(Ok((key, row))),
                    Ok(false) => None,
                    Err(error) => Some(Err(error)),
                }
            }
            None => Some(Ok((key, row))),
        }
    });

    Ok(Box::new(rows))
}

/// Reads the rows `access` names: every row, the row with one key, or the rows an index bound
/// selects.
///
/// [`fetch`] checks its WHERE clause against each of them, so they are candidates only, and a
/// lookup must never miss a row the clause accepts. When it could, every row is read and the
/// clause decides, as it does without keyed access: when the key does not convert to the primary
/// key's type, and when an index bound is not of the type of the column the index holds, since
/// a storage orders index entries of different types apart.
fn read<'a, T: GStore>(
    storage: &'a T,
    stmt_context: StatementContext<'a>,
    table_name: &'a str,
    access: &'a TableAccessPlan,
) -> Result<RowIter<'a>> {
    match access {
        TableAccessPlan::PrimaryKey { expr } => {
            if let Ok(key) = evaluate_primary_key(storage, stmt_context, None, table_name, expr) {
                let row = storage
                    .fetch_data(table_name, &key)?
                    .map(|values| (key, values));

                return Ok(Box::new(row.into_iter().map(Ok)));
            }
        }
        TableAccessPlan::Index {
            name,
            asc,
            predicate,
        } => {
            if let Ok(predicate) =
                evaluate_index_predicate(storage, stmt_context, predicate.as_ref())
                && predicate.as_ref().is_none_or(|(_, value)| {
                    indexed_type(stmt_context, table_name, name)
                        .is_some_and(|data_type| value.validate_type(data_type).is_ok())
                })
            {
                return storage.scan_indexed_data(table_name, name, *asc, predicate);
            }
        }
        TableAccessPlan::FullScan | TableAccessPlan::ProjectedScan { .. } => {}
    }

    storage.scan_data(table_name, ScanColumns::All)
}

/// The type of the column `index_name` holds, if it holds a column rather than an expression.
fn indexed_type<'a>(
    stmt_context: StatementContext<'a>,
    table_name: &str,
    index_name: &str,
) -> Option<&'a DataType> {
    let schema = stmt_context.schema_map.get(table_name)?;
    let index = schema
        .indexes
        .iter()
        .find(|index| index.name == index_name)?;
    let Expr::Identifier(column) = &index.expr else {
        return None;
    };

    schema
        .column_defs
        .as_ref()?
        .iter()
        .find(|column_def| &column_def.name == column)
        .map(|column_def| &column_def.data_type)
}

/// The key `expr` names in `table_name`, converted to the type of its primary key.
pub(super) fn evaluate_primary_key<'a, 'b: 'a, T: GStore>(
    storage: &'a T,
    stmt_context: StatementContext<'a>,
    context: Option<&Rc<RowContext<'b>>>,
    table_name: &str,
    expr: &'a ExprPlan,
) -> Result<Key> {
    let schema = stmt_context.schema_map.get(table_name).ok_or_else(|| {
        QueryError::UnreachableTableSchemaMissingAfterPreparation(table_name.to_owned())
    })?;
    let evaluated = evaluate(storage, stmt_context, context, None, expr)?;
    let column_def = schema
        .column_defs
        .as_ref()
        .and_then(|column_defs| {
            column_defs
                .iter()
                .find(|column_def| column_def.unique.is_some_and(|u| u.is_primary))
        })
        .ok_or_else(|| QueryError::PrimaryKeyColumnNotFound(table_name.to_owned()))?;
    let value = evaluated.try_into_value(&column_def.data_type, column_def.nullable)?;

    Key::try_from(value)
}

/// The bound an index scan compares its values with, if it has one.
pub(super) fn evaluate_index_predicate<'a, T: GStore>(
    storage: &'a T,
    stmt_context: StatementContext<'a>,
    predicate: Option<&'a IndexPredicatePlan>,
) -> Result<Option<(&'a IndexOperator, Value)>> {
    let Some(predicate) = predicate else {
        return Ok(None);
    };
    let evaluated = evaluate(storage, stmt_context, None, None, &predicate.expr)?;

    Ok(Some((&predicate.operator, evaluated.try_into()?)))
}

pub fn fetch_columns(stmt_context: StatementContext<'_>, table_name: &str) -> Result<Vec<String>> {
    let columns = stmt_context
        .schema_map
        .get(table_name)
        .ok_or_else(|| FetchError::TableNotFound(table_name.to_owned()))?
        .column_defs
        .as_ref()
        .map_or_else(
            || vec![SCHEMALESS_DOC_COLUMN.to_owned()],
            |column_defs| {
                column_defs
                    .iter()
                    .map(|column_def| column_def.name.clone())
                    .collect()
            },
        );

    Ok(columns)
}

pub fn fetch_referencings(schema_map: &SchemaMap, table_name: &str) -> Vec<Referencing> {
    schema_map
        .iter()
        .flat_map(|(name, schema)| {
            schema
                .foreign_keys
                .iter()
                .filter(move |foreign_key| {
                    foreign_key.referenced_table_name == table_name && name != table_name
                })
                .map(move |foreign_key| Referencing {
                    table_name: name.clone(),
                    foreign_key: foreign_key.clone(),
                })
        })
        .collect()
}
