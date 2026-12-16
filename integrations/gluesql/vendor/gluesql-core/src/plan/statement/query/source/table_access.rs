mod index_predicate;

pub use index_predicate::IndexPredicatePlan;

use {
    crate::plan::ExprPlan,
    serde::{Deserialize, Serialize},
};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TableAccessPlan {
    FullScan,
    ProjectedScan {
        /// Original column names in schema order.
        columns: Vec<String>,
    },
    PrimaryKey {
        expr: ExprPlan,
    },
    Index {
        name: String,
        asc: Option<bool>,
        predicate: Option<IndexPredicatePlan>,
    },
}

impl TableAccessPlan {
    /// The expression this access evaluates to find its rows: a primary key, or an index bound.
    pub fn expr(&self) -> Option<&ExprPlan> {
        match self {
            Self::PrimaryKey { expr }
            | Self::Index {
                predicate: Some(IndexPredicatePlan { expr, .. }),
                ..
            } => Some(expr),
            Self::FullScan
            | Self::ProjectedScan { .. }
            | Self::Index {
                predicate: None, ..
            } => None,
        }
    }

    /// The expression this access evaluates to find its rows: a primary key, or an index bound.
    pub fn expr_mut(&mut self) -> Option<&mut ExprPlan> {
        match self {
            Self::PrimaryKey { expr }
            | Self::Index {
                predicate: Some(IndexPredicatePlan { expr, .. }),
                ..
            } => Some(expr),
            Self::FullScan
            | Self::ProjectedScan { .. }
            | Self::Index {
                predicate: None, ..
            } => None,
        }
    }
}
