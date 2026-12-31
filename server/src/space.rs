//! How much each person may keep here. Set by the administrators, in the database only.

use rusqlite::Connection;
use serde::Serialize;

use crate::admin::size;
use crate::error::Result;

const GB: f64 = 1e9;

/// Bytes; None: no limit.
pub type Limit = Option<u64>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct Space {
    /// With the whole size of uploads under way.
    #[serde(rename = "usedBytes")]
    pub used: u64,
    #[serde(rename = "limitBytes")]
    pub limit: Limit,
}

impl Space {
    pub fn of(db: &Connection, account: i64, now: i64) -> Result<Self> {
        let used = "SELECT coalesce(sum(size_bytes), 0) FROM media WHERE account_id = ? AND expires_at > ?";
        let used: i64 = db.query_row(used, [account, now], |row| row.get(0))?;
        let own_limit = "SELECT space_limit_bytes FROM account WHERE id = ?";
        let limit = match own(db.query_row(own_limit, [account], |row| row.get(0))?) {
            Some(limit) => limit,
            None => common(db)?,
        };
        Ok(Self {
            used: used as u64,
            limit,
        })
    }

    pub fn takes(&self, bytes: u64) -> bool {
        self.limit
            .is_none_or(|limit| self.used.saturating_add(bytes) <= limit)
    }

    /// Of the limit, 100 at most.
    pub fn percent(&self) -> Option<u64> {
        let limit = u128::from(self.limit?.max(1));
        Some((u128::from(self.used) * 100 / limit).min(100) as u64)
    }

    pub fn is_near(&self) -> bool {
        self.percent().is_some_and(|percent| percent >= 80)
    }

    pub fn is_full(&self) -> bool {
        self.percent() == Some(100)
    }

    pub fn is_over(&self) -> bool {
        self.limit.is_some_and(|limit| self.used > limit)
    }

    /// "1.2 of 10 GB"
    pub fn text(&self) -> String {
        let used = short(self.used);
        let Some(limit) = self.limit else {
            return used;
        };
        let limit = short(limit);
        let unit = limit.split_once(' ').map_or("", |(_, unit)| unit);
        let used = used.strip_suffix(unit).map_or(&*used, str::trim_end);
        format!("{used} of {limit}")
    }
}

/// "1 GB" and not "1.0 GB".
pub fn short(bytes: u64) -> String {
    size(bytes).replace(".0 ", " ")
}

/// For the field.
pub fn gigabytes(limit: &Limit) -> String {
    limit.map_or(String::new(), |bytes| (bytes as f64 / GB).to_string())
}

/// None: not a size that can be meant.
pub fn from_gigabytes(text: &str) -> Limit {
    let number: f64 = text.trim().parse().ok()?;
    (0.01..=1e6)
        .contains(&number)
        .then(|| (number * GB).round() as u64)
}

/// In the columns 0 is no limit.
fn from_column(bytes: i64) -> Limit {
    (bytes > 0).then_some(bytes as u64)
}

fn to_column(limit: Limit) -> i64 {
    limit.map_or(0, |bytes| bytes as i64)
}

pub fn common(db: &Connection) -> Result<Limit> {
    let sql = "SELECT space_limit_bytes FROM setting";
    Ok(from_column(db.query_row(sql, [], |row| row.get(0))?))
}

pub fn set_common(db: &Connection, limit: Limit) -> Result<()> {
    let sql = "UPDATE setting SET space_limit_bytes = ?";
    db.execute(sql, [to_column(limit)])?;
    Ok(())
}

/// Of `account.space_limit_bytes`. None: the common one is for this account.
pub fn own(bytes: Option<i64>) -> Option<Limit> {
    bytes.map(from_column)
}

/// `limit` None: the account goes back to the common one. False: there is no such account.
pub fn set_own(db: &Connection, account: i64, limit: Option<Limit>) -> Result<bool> {
    let sql = "UPDATE account SET space_limit_bytes = ? WHERE id = ?";
    Ok(db.execute(sql, (limit.map(to_column), account))? == 1)
}
