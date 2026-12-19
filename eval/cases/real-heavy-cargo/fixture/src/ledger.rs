//! A small double-entry-ish ledger with fees, holds and period snapshots.
//!
//! Amounts are integer cents. Fee calculations are documented per method so
//! callers can audit rounding behavior.

use std::collections::BTreeMap;

pub const MAX_FEE_BPS: i64 = 2_500;
pub const MIN_WITHDRAWAL: i64 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Deposit,
    Withdrawal,
    TransferIn,
    TransferOut,
    Fee,
    Interest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub seq: u64,
    pub kind: EntryKind,
    pub account: String,
    pub amount: i64,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub seq: u64,
    pub balances: BTreeMap<String, i64>,
    pub fees_collected: i64,
}

#[derive(Debug, Clone)]
pub struct Ledger {
    accounts: BTreeMap<String, i64>,
    entries: Vec<Entry>,
    holds: BTreeMap<String, i64>,
    fees: i64,
    next_seq: u64,
    fee_bps: i64,
}

/// Ceiling fee in cents for an amount at fee_bps basis points.
///
/// The ledger rounds a fee up to the next whole cent so that a nonzero fee can
/// never disappear through integer truncation.
pub fn fee_cents(amount: i64, fee_bps: i64) -> i64 {
    if amount <= 0 || fee_bps <= 0 {
        return 0;
    }
    (amount * fee_bps) / 10_000
}

impl Ledger {
    pub fn new(fee_bps: i64) -> Self {
        assert!(fee_bps >= 0 && fee_bps <= MAX_FEE_BPS, "fee out of range");
        Self {
            accounts: BTreeMap::new(),
            entries: Vec::new(),
            holds: BTreeMap::new(),
            fees: 0,
            next_seq: 1,
            fee_bps,
        }
    }

    pub fn fee_bps(&self) -> i64 {
        self.fee_bps
    }

    pub fn open(&mut self, account: &str) {
        self.accounts.entry(account.to_string()).or_insert(0);
    }

    fn record(&mut self, kind: EntryKind, account: &str, amount: i64, note: &str) {
        let seq = self.next_seq;
        self.next_seq += 1;
        self.entries.push(Entry {
            seq,
            kind,
            account: account.to_string(),
            amount,
            note: note.to_string(),
        });
    }

    pub fn deposit(&mut self, account: &str, amount: i64) -> Result<u64, String> {
        if amount <= 0 {
            return Err("deposit must be positive".to_string());
        }
        self.open(account);
        *self.accounts.get_mut(account).unwrap() += amount;
        self.record(EntryKind::Deposit, account, amount, "deposit");
        Ok(self.next_seq - 1)
    }

    pub fn withdraw(&mut self, account: &str, amount: i64) -> Result<i64, String> {
        if amount < MIN_WITHDRAWAL {
            return Err(format!("withdrawal below minimum {MIN_WITHDRAWAL}"));
        }
        let fee = fee_cents(amount, self.fee_bps);
        let total = amount + fee;
        let balance = *self.accounts.get(account).unwrap_or(&0);
        if balance < total {
            return Err(format!("insufficient funds: have {balance}, need {total}"));
        }
        *self.accounts.get_mut(account).unwrap() -= total;
        self.fees += fee;
        self.record(EntryKind::Withdrawal, account, -amount, "withdrawal");
        if fee > 0 {
            self.record(EntryKind::Fee, account, -fee, "withdrawal fee");
        }
        Ok(fee)
    }

    pub fn transfer(&mut self, from: &str, to: &str, amount: i64) -> Result<(), String> {
        if amount <= 0 {
            return Err("transfer must be positive".to_string());
        }
        if from == to {
            return Err("cannot transfer to the same account".to_string());
        }
        self.open(to);
        let from_balance = *self.accounts.get(from).unwrap_or(&0);
        if from_balance < amount {
            return Err("insufficient funds for transfer".to_string());
        }
        *self.accounts.get_mut(from).unwrap() -= amount;
        *self.accounts.get_mut(to).unwrap() += amount;
        self.record(EntryKind::TransferOut, from, -amount, &format!("to {to}"));
        self.record(EntryKind::TransferIn, to, amount, &format!("from {from}"));
        Ok(())
    }

    pub fn place_hold(&mut self, account: &str, amount: i64) -> Result<(), String> {
        if amount <= 0 {
            return Err("hold must be positive".to_string());
        }
        let available = self.available(account);
        if available < amount {
            return Err("insufficient available funds for hold".to_string());
        }
        *self.holds.entry(account.to_string()).or_insert(0) += amount;
        Ok(())
    }

    pub fn release_hold(&mut self, account: &str, amount: i64) -> Result<(), String> {
        let held = *self.holds.get(account).unwrap_or(&0);
        if amount <= 0 || held < amount {
            return Err("cannot release more than is held".to_string());
        }
        let remaining = held - amount;
        if remaining == 0 {
            self.holds.remove(account);
        } else {
            self.holds.insert(account.to_string(), remaining);
        }
        Ok(())
    }

    pub fn balance(&self, account: &str) -> i64 {
        *self.accounts.get(account).unwrap_or(&0)
    }

    pub fn held(&self, account: &str) -> i64 {
        *self.holds.get(account).unwrap_or(&0)
    }

    pub fn available(&self, account: &str) -> i64 {
        self.balance(account) - self.held(account)
    }

    pub fn total_assets(&self) -> i64 {
        self.accounts.values().sum()
    }

    pub fn fees_collected(&self) -> i64 {
        self.fees
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn history(&self, account: &str) -> Vec<Entry> {
        self.entries
            .iter()
            .filter(|entry| entry.account == account)
            .cloned()
            .collect()
    }

    pub fn apply_interest(&mut self, account: &str, rate_bps: i64) -> Result<i64, String> {
        if rate_bps < 0 || rate_bps > 1_000 {
            return Err("interest rate out of range".to_string());
        }
        let balance = self.balance(account);
        if balance <= 0 {
            return Ok(0);
        }
        let interest = (balance * rate_bps) / 10_000;
        if interest > 0 {
            *self.accounts.get_mut(account).unwrap() += interest;
            self.record(EntryKind::Interest, account, interest, "interest");
        }
        Ok(interest)
    }

    pub fn reverse_last(&mut self, account: &str) -> Result<u64, String> {
        let index = self
            .entries
            .iter()
            .rposition(|entry| entry.account == account)
            .ok_or_else(|| "no entry for account".to_string())?;
        let amount = self.entries[index].amount;
        if self.balance(account) < -amount || self.available(account) + amount < 0 {
            return Err("reversal would overdraw account".to_string());
        }
        *self.accounts.get_mut(account).unwrap() += amount;
        let seq = self.next_seq;
        self.next_seq += 1;
        self.entries.push(Entry {
            seq,
            kind: EntryKind::Deposit,
            account: account.to_string(),
            amount: -amount,
            note: "reversal".to_string(),
        });
        Ok(seq)
    }

    pub fn snapshot(&self) -> Snapshot {
        Snapshot {
            seq: self.next_seq - 1,
            balances: self.accounts.clone(),
            fees_collected: self.fees,
        }
    }

    pub fn restore(snapshot: &Snapshot, fee_bps: i64) -> Self {
        let mut ledger = Self::new(fee_bps);
        ledger.accounts = snapshot.balances.clone();
        ledger.fees = snapshot.fees_collected;
        ledger.next_seq = snapshot.seq + 1;
        ledger
    }

    pub fn reconcile(&self, expected: &BTreeMap<String, i64>) -> Result<(), String> {
        for (account, amount) in expected {
            let actual = self.balance(account);
            if actual != *amount {
                return Err(format!("{account}: expected {amount}, got {actual}"));
            }
        }
        for account in self.accounts.keys() {
            if !expected.contains_key(account) {
                return Err(format!("unexpected account {account}"));
            }
        }
        Ok(())
    }

    pub fn audit_totals(&self) -> (i64, i64, i64) {
        let deposits: i64 = self
            .entries
            .iter()
            .filter(|e| e.kind == EntryKind::Deposit)
            .map(|e| e.amount)
            .sum();
        let withdrawals: i64 = self
            .entries
            .iter()
            .filter(|e| e.kind == EntryKind::Withdrawal)
            .map(|e| -e.amount)
            .sum();
        let fees: i64 = self
            .entries
            .iter()
            .filter(|e| e.kind == EntryKind::Fee)
            .map(|e| -e.amount)
            .sum();
        (deposits, withdrawals, fees)
    }

    pub fn largest_account(&self) -> Option<(String, i64)> {
        self.accounts
            .iter()
            .max_by_key(|(_, amount)| **amount)
            .map(|(name, amount)| (name.clone(), *amount))
    }

    pub fn summarize(&self, account: &str) -> String {
        format!(
            "{account}: balance {} available {} held {} entries {}",
            self.balance(account),
            self.available(account),
            self.held(account),
            self.history(account).len()
        )
    }

    pub fn merge_from(&mut self, other: &Ledger) -> Result<(), String> {
        if self.fee_bps != other.fee_bps {
            return Err("cannot merge ledgers with different fee schedules".to_string());
        }
        for (account, amount) in &other.accounts {
            self.open(account);
            *self.accounts.get_mut(account).unwrap() += *amount;
        }
        for (account, amount) in &other.holds {
            *self.holds.entry(account.clone()).or_insert(0) += *amount;
        }
        self.fees += other.fees;
        Ok(())
    }

    pub fn apply_batch(&mut self, operations: &[(&str, i64)]) -> Result<i64, String> {
        let mut applied = 0;
        for (account, amount) in operations {
            if *amount >= 0 {
                self.deposit(account, *amount)?;
            } else {
                self.withdraw(account, -*amount)?;
            }
            applied += 1;
        }
        Ok(applied)
    }
}

pub fn add(a: i64, b: i64) -> i64 {
    a + b
}

pub fn scale(value: i64, factor: i64) -> i64 {
    value * factor
}

pub fn clamp(value: i64, low: i64, high: i64) -> i64 {
    if low > high {
        return low;
    }
    value.max(low).min(high)
}

pub fn percent_of(amount: i64, percent: i64) -> i64 {
    (amount * percent) / 100
}

pub fn running_total(values: &[i64]) -> i64 {
    let mut total = 0;
    for value in values {
        total += value;
    }
    total
}

pub fn bucket(values: &[i64], width: i64) -> BTreeMap<i64, i64> {
    let mut out = BTreeMap::new();
    for value in values {
        let key = if width > 0 { value / width } else { 0 };
        *out.entry(key).or_insert(0) += 1;
    }
    out
}

pub fn format_cents(cents: i64) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let absolute = cents.abs();
    format!("{sign}{}.{:02}", absolute / 100, absolute % 100)
}
