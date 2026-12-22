//! API tokens: what a script, a CI job or a monitoring system logs in with, with roles of
//! its own, kept to some plans if wanted, and an end.
//!
//! A token is "qrt_<id>_<secret>": the ID (8 letters and digits) finds it, the secret (43
//! letters and digits, 256 bits) proves it. Only the SHA-256 of the secret is kept, in
//! tokens.json in the gateway's folder: a random secret that long needs no slow hash, and a
//! copy of the file gives no token. The whole token is shown once, when it is made.
//!
//! A token kept to some plans reaches only their own routes (their backup, their retention,
//! their snapshots, their operations: roles.rs in_scope). A token never passes a protected
//! operation (the keys, quickrest's own state, the people and the tokens): those need a person.
//!
//! A broken tokens.json lets no token in and is never written over.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::auth::{Identity, Kind};
use crate::roles::{self, MAX_PLANS};
use crate::{random, storage, text};

/// The tokens.
pub const TOKENS_FILE: &str = "tokens.json";
/// What every token starts with, so that a leaked one is recognized (secret scanners).
pub const PREFIX: &str = "qrt_";
/// Tokens kept at most.
pub const MAX_TOKENS: usize = 100;
/// The longest name of a token.
pub const MAX_NAME: usize = 64;
/// The longest life of a token, in days.
pub const MAX_DAYS: i64 = 3650;
/// Characters of the secret part.
const SECRET_LENGTH: usize = 43;
/// Characters of the ID.
const ID_LENGTH: usize = 8;
/// The letters of an ID.
const ID_ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
/// The letters of a secret: no "_" or "-", so a token reads (and splits) the same everywhere.
const SECRET_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
/// A last use is written to the file at most this often (seconds): a script calling every
/// second must not write a file every second.
const LAST_USED_WRITE: i64 = 600;
/// tokens.json larger than this is broken.
const MAX_FILE: u64 = 1024 * 1024;

// ---------------------------
//   Token
// ---------------------------
/// A token as kept.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Token {
    /// The ID, in the token itself.
    id: String,
    /// What it is for.
    name: String,
    /// The roles.
    roles: Vec<String>,
    /// The plans it is kept to; None: every plan.
    #[serde(default)]
    plans: Option<Vec<String>>,
    /// SHA-256 of the secret, hex.
    hash: String,
    /// When it was made (Unix seconds).
    created: i64,
    /// Who made it.
    by: String,
    /// When it ends; None: never.
    #[serde(default)]
    expires: Option<i64>,
    /// When it was last used, as last written.
    #[serde(default)]
    last_used: Option<i64>,
}

// ---------------------------
//   Kept
// ---------------------------
/// The tokens and their state, under one lock.
struct Kept {
    /// The tokens.
    tokens: Vec<Token>,
    /// tokens.json could not be read.
    broken: bool,
    /// ID -> the last use not written yet.
    used: HashMap<String, i64>,
}

// ---------------------------
//   TokenError
// ---------------------------
/// A change that cannot be made: a code the page translates, or a file that cannot be written.
#[derive(Debug)]
pub enum TokenError {
    /// The page's code.
    Code(&'static str),
    /// tokens.json could not be written.
    Io(io::Error),
}

// ---------------------------
//   now
// ---------------------------
/// The Unix time in seconds.
fn now() -> i64 {
    crate::totp::now()
}

// ---------------------------
//   hash_of
// ---------------------------
/// SHA-256 of a secret, hex.
fn hash_of(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

// ---------------------------
//   lock
// ---------------------------
/// Take a mutex; a poisoned one is used as it is.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------
//   Tokens
// ---------------------------
/// The API tokens.
pub struct Tokens {
    /// tokens.json.
    path: PathBuf,
    /// What it holds.
    kept: Mutex<Kept>,
}

// ---------------------------
//   Tokens impl
// ---------------------------
impl Tokens {
    /// Read tokens.json in folder.
    pub fn new(folder: &Path) -> Self {
        let path = folder.join(TOKENS_FILE);
        let (tokens, broken) = match storage::read_small(&path, MAX_FILE) {
            Ok(None) => (Vec::new(), false),
            Ok(Some(data)) => match serde_json::from_slice::<Vec<Token>>(&data) {
                Ok(tokens) => (tokens, false),
                Err(_) => (Vec::new(), true),
            },
            Err(_) => (Vec::new(), true),
        };
        Self {
            path,
            kept: Mutex::new(Kept {
                tokens,
                broken,
                used: HashMap::new(),
            }),
        }
    }

    /// Whether tokens.json could not be read.
    pub fn broken(&self) -> bool {
        lock(&self.kept).broken
    }

    /// Write tokens.json, with the last uses not written yet; never over a broken one.
    fn save(&self, kept: &mut Kept) -> io::Result<()> {
        if kept.broken {
            return Err(io::Error::other(format!("{TOKENS_FILE} is broken: fix or remove it by hand")));
        }
        let used = std::mem::take(&mut kept.used);
        for token in &mut kept.tokens {
            if let Some(at) = used.get(&token.id) {
                token.last_used = Some(*at);
            }
        }
        storage::write_atomic(&self.path, &serde_json::to_vec(&kept.tokens).unwrap_or_default())
    }

    /// Who an "Authorization: Bearer qrt_..." header is: a token that exists, has not ended
    /// and whose secret matches (constant time); None otherwise, and for any other header.
    pub fn check(&self, header: &str) -> Option<Identity> {
        let token = header.strip_prefix("Bearer ")?.trim().strip_prefix(PREFIX)?;
        let (id, secret) = token.split_once('_')?;
        let wanted = hash_of(secret);
        let mut kept = lock(&self.kept);
        let at = now();
        let found = kept.tokens.iter().find(|t| t.id == id)?.clone();
        let right: bool = found.hash.as_bytes().ct_eq(wanted.as_bytes()).into();
        if !right || found.expires.is_some_and(|end| end <= at) || found.roles.is_empty() {
            return None;
        }
        kept.used.insert(found.id.clone(), at);
        if found.last_used.is_none_or(|last| at - last >= LAST_USED_WRITE) {
            // Best effort: a last use not written is written with the next change.
            let _ = self.save(&mut kept);
        }
        Some(Identity {
            name: found.name,
            kind: Kind::Token,
            roles: found.roles,
            plans: found.plans,
            subject: String::new(),
        })
    }

    /// The tokens, without their hashes, newest first.
    pub fn list(&self) -> Vec<Value> {
        let kept = lock(&self.kept);
        let mut list: Vec<Value> = kept
            .tokens
            .iter()
            .map(|t| {
                let used = kept.used.get(&t.id).copied().or(t.last_used);
                json!({"id": t.id, "name": t.name, "roles": t.roles, "plans": t.plans, "created": t.created,
                       "by": t.by, "expires": t.expires, "last_used": used,
                       "expired": t.expires.is_some_and(|end| end <= now())})
            })
            .collect();
        list.sort_by_key(|t| std::cmp::Reverse(t["created"].as_i64()));
        list
    }

    /// Make a token: name, roles, the plans it is kept to (None: every plan), its life in
    /// days (None: never ends). Returns it whole, to show once, and its ID.
    pub fn create(
        &self,
        name: &str,
        roles: &[String],
        plans: Option<Vec<String>>,
        days: Option<i64>,
        by: &str,
    ) -> Result<(String, String), TokenError> {
        let name = name.trim();
        if name.is_empty() || name.chars().count() > MAX_NAME || !text::printable(name) {
            return Err(TokenError::Code("token_name_invalid"));
        }
        let roles = roles::parse(roles.iter().map(String::as_str)).ok_or(TokenError::Code("roles_invalid"))?;
        if let Some(plans) = &plans
            && (plans.is_empty()
                || plans.len() > MAX_PLANS
                || !plans
                    .iter()
                    .all(|p| p.len() == ID_LENGTH && p.bytes().all(|b| ID_ALPHABET.contains(&b))))
        {
            return Err(TokenError::Code("token_plans_invalid"));
        }
        if days.is_some_and(|d| !(1..=MAX_DAYS).contains(&d)) {
            return Err(TokenError::Code("token_days_invalid"));
        }
        let mut kept = lock(&self.kept);
        if kept.broken {
            return Err(TokenError::Code("tokens_file_broken"));
        }
        if kept.tokens.len() >= MAX_TOKENS {
            return Err(TokenError::Code("too_many_tokens"));
        }
        let id = loop {
            let id = random::choice(ID_ALPHABET, ID_LENGTH);
            if !kept.tokens.iter().any(|t| t.id == id) {
                break id;
            }
        };
        let secret = random::choice(SECRET_ALPHABET, SECRET_LENGTH);
        let at = now();
        kept.tokens.push(Token {
            id: id.clone(),
            name: name.to_string(),
            roles,
            plans,
            hash: hash_of(&secret),
            created: at,
            by: by.to_string(),
            expires: days.map(|d| at + d * 86400),
            last_used: None,
        });
        if let Err(err) = self.save(&mut kept) {
            kept.tokens.pop();
            return Err(TokenError::Io(err));
        }
        Ok((format!("{PREFIX}{id}_{secret}"), id))
    }

    /// Revoke a token; its name, for the audit.
    pub fn revoke(&self, id: &str) -> Result<String, TokenError> {
        let mut kept = lock(&self.kept);
        if kept.broken {
            return Err(TokenError::Code("tokens_file_broken"));
        }
        let Some(index) = kept.tokens.iter().position(|t| t.id == id) else {
            return Err(TokenError::Code("not_found"));
        };
        let token = kept.tokens.remove(index);
        if let Err(err) = self.save(&mut kept) {
            kept.tokens.insert(index, token);
            return Err(TokenError::Io(err));
        }
        kept.used.remove(id);
        Ok(token.name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens() {
        let dir = tempfile::tempdir().unwrap();
        let tokens = Tokens::new(dir.path());
        let operator = vec!["operator".to_string()];
        let plans = Some(vec!["abcd1234".to_string()]);
        assert!(matches!(
            tokens.create(" ", &operator, None, None, "admin"),
            Err(TokenError::Code("token_name_invalid"))
        ));
        assert!(matches!(
            tokens.create("ci", &[], None, None, "admin"),
            Err(TokenError::Code("roles_invalid"))
        ));
        assert!(matches!(
            tokens.create("ci", &operator, Some(vec!["../x".into()]), None, "admin"),
            Err(TokenError::Code("token_plans_invalid"))
        ));
        assert!(matches!(
            tokens.create("ci", &operator, Some(vec![]), None, "admin"),
            Err(TokenError::Code("token_plans_invalid"))
        ));
        assert!(matches!(
            tokens.create("ci", &operator, None, Some(0), "admin"),
            Err(TokenError::Code("token_days_invalid"))
        ));
        let (token, id) = tokens.create("ci", &operator, plans.clone(), Some(30), "admin").unwrap();
        assert!(token.starts_with(&format!("qrt_{id}_")));
        assert!(token[13..].bytes().all(|b| b.is_ascii_alphanumeric()) && token.len() == 13 + 43);
        let who = tokens.check(&format!("Bearer {token}")).unwrap();
        assert_eq!((who.kind, who.name.as_str(), who.plans.clone()), (Kind::Token, "ci", plans));
        assert_eq!(who.audit_name(), "token:ci");
        assert!(tokens.check(&format!("Bearer {token}x")).is_none());
        assert!(tokens.check(&format!("Basic {token}")).is_none());
        assert!(tokens.check("Bearer qrt_nope_nope").is_none());
        assert!(tokens.check("Bearer something").is_none());
        // Kept, and its first use written.
        let again = Tokens::new(dir.path());
        assert!(again.check(&format!("Bearer {token}")).is_some());
        let listed = again.list();
        assert_eq!(listed.len(), 1);
        assert!(listed[0]["last_used"].is_i64());
        assert!(listed[0].get("hash").is_none());
        assert!(
            !std::fs::read_to_string(dir.path().join(TOKENS_FILE))
                .unwrap()
                .contains(&token[13..])
        );

        // An ended token is refused.
        let (old, old_id) = again.create("old", &operator, None, Some(1), "admin").unwrap();
        {
            let mut kept = lock(&again.kept);
            kept.tokens.iter_mut().find(|t| t.id == old_id).unwrap().expires = Some(now() - 1);
        }
        assert!(again.check(&format!("Bearer {old}")).is_none());
        assert_eq!(again.list().iter().filter(|t| t["expired"] == true).count(), 1);

        assert_eq!(again.revoke(&id).unwrap(), "ci");
        assert!(again.check(&format!("Bearer {token}")).is_none());
        assert!(matches!(again.revoke(&id), Err(TokenError::Code("not_found"))));

        std::fs::write(dir.path().join(TOKENS_FILE), "[broken").unwrap();
        let broken = Tokens::new(dir.path());
        assert!(broken.broken());
        assert!(broken.check(&format!("Bearer {old}")).is_none());
        assert!(matches!(
            broken.create("x", &operator, None, None, "admin"),
            Err(TokenError::Code("tokens_file_broken"))
        ));
        assert_eq!(std::fs::read_to_string(dir.path().join(TOKENS_FILE)).unwrap(), "[broken");
    }
}
