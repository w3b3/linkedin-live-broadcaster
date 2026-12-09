use crate::domain::{Owner, TargetMode};
use serde::{Deserialize, Serialize};
use std::{
    fmt, fs,
    io::Write,
    path::{Path, PathBuf},
};

pub const CLIENT_ID_FILE: &str = ".linkedin_client_id";
pub const CLIENT_SECRET_FILE: &str = ".linkedin_client_secret";
pub const TOKENS_FILE: &str = ".linkedin_tokens.json";

/// Secret wrapper that redacts its contents in `Debug` output and has no `Display` impl.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretString(String);

impl SecretString {
    pub fn new(value: impl Into<String>) -> Option<Self> {
        let trimmed = value.into().trim().to_string();
        if trimmed.is_empty() {
            None
        } else {
            Some(Self(trimmed))
        }
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SecretString {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}

#[derive(Debug, Clone)]
pub struct Credentials {
    pub client_id: String,
    pub client_secret: SecretString,
}

impl Credentials {
    /// Loads credentials from `LINKEDIN_CLIENT_ID` / `LINKEDIN_CLIENT_SECRET` env vars,
    /// falling back to `.linkedin_client_id` and `.linkedin_client_secret` in `root`.
    pub fn load(root: &Path) -> Option<Self> {
        Self::load_with_env(root, |key| std::env::var(key).ok())
    }

    pub fn load_with_env<F>(root: &Path, env_get: F) -> Option<Self>
    where
        F: Fn(&str) -> Option<String>,
    {
        let client_id = env_get("LINKEDIN_CLIENT_ID")
            .and_then(trim_non_empty)
            .or_else(|| read_trimmed_file(&root.join(CLIENT_ID_FILE)))?;

        let client_secret = env_get("LINKEDIN_CLIENT_SECRET")
            .and_then(SecretString::new)
            .or_else(|| {
                read_trimmed_file(&root.join(CLIENT_SECRET_FILE)).and_then(SecretString::new)
            })?;

        Some(Self {
            client_id,
            client_secret,
        })
    }
}

fn trim_non_empty(value: String) -> Option<String> {
    let trimmed = value.trim().to_string();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

fn read_trimmed_file(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().and_then(trim_non_empty)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedSession {
    pub mode: TargetMode,
    pub token: SecretString,
    pub owner: Option<Owner>,
}

#[derive(Serialize, Deserialize)]
struct StoredTokenFile {
    mode: TargetMode,
    token: String,
    #[serde(default)]
    owner: Option<Owner>,
}

#[derive(Debug, Clone)]
pub struct TokenStore {
    path: PathBuf,
}

impl TokenStore {
    pub fn new(root: &Path) -> Self {
        Self {
            path: root.join(TOKENS_FILE),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Option<PersistedSession> {
        let raw = fs::read_to_string(&self.path).ok()?;
        let parsed: StoredTokenFile = serde_json::from_str(&raw).ok()?;
        let token = SecretString::new(parsed.token)?;
        Some(PersistedSession {
            mode: parsed.mode,
            token,
            owner: parsed.owner,
        })
    }

    /// Atomically persists the token file with owner-only (`0o600`) permissions on Unix.
    pub fn save(&self, session: &PersistedSession) -> Result<(), std::io::Error> {
        let payload = StoredTokenFile {
            mode: session.mode,
            token: session.token.expose().to_string(),
            owner: session.owner.clone(),
        };
        let bytes = serde_json::to_vec(&payload)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;

        let parent = self.path.parent().unwrap_or_else(|| Path::new("."));
        let tmp_name = format!(
            ".linkedin_tokens.tmp.{}",
            crate::domain::random_hex(8).unwrap_or_else(|_| std::process::id().to_string())
        );
        let tmp_path = parent.join(tmp_name);

        let write_result = write_private_file(&tmp_path, &bytes);
        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        if let Err(err) = fs::rename(&tmp_path, &self.path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        Ok(())
    }

    pub fn clear(&self) -> Result<(), std::io::Error> {
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        }
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    let mut opts = fs::OpenOptions::new();
    opts.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn secret_string_redacts_in_debug_and_rejects_blank() {
        assert!(SecretString::new("   \n\t ").is_none());
        let s = SecretString::new("  top_secret_val \n").unwrap();
        assert_eq!(s.expose(), "top_secret_val");
        let debug = format!("{s:?}");
        assert_eq!(debug, "[REDACTED]");
        assert!(!debug.contains("top_secret_val"));
    }

    #[test]
    fn credentials_prefer_env_and_fallback_to_files() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join(CLIENT_ID_FILE), "file_id\n").unwrap();
        fs::write(dir.path().join(CLIENT_SECRET_FILE), "file_secret\n").unwrap();

        let from_files = Credentials::load_with_env(dir.path(), |_| None).unwrap();
        assert_eq!(from_files.client_id, "file_id");
        assert_eq!(from_files.client_secret.expose(), "file_secret");

        let from_env = Credentials::load_with_env(dir.path(), |k| match k {
            "LINKEDIN_CLIENT_ID" => Some("env_id".into()),
            "LINKEDIN_CLIENT_SECRET" => Some("env_secret".into()),
            _ => None,
        })
        .unwrap();
        assert_eq!(from_env.client_id, "env_id");
        assert_eq!(from_env.client_secret.expose(), "env_secret");
    }

    #[test]
    fn token_store_round_trips_and_sets_owner_only_permissions() {
        let dir = tempdir().unwrap();
        let store = TokenStore::new(dir.path());
        assert!(store.load().is_none());

        let saved = PersistedSession {
            mode: TargetMode::Organization,
            token: SecretString::new("oauth_access_tok").unwrap(),
            owner: Some(Owner {
                urn: "urn:li:organization:123".into(),
                name: "Demo Page".into(),
            }),
        };

        store.save(&saved).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(store.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = store.load().unwrap();
        assert_eq!(loaded, saved);

        store.clear().unwrap();
        assert!(store.load().is_none());
    }

    #[test]
    fn token_store_loads_legacy_v1_token_file_without_owner() {
        let dir = tempdir().unwrap();
        fs::write(
            dir.path().join(TOKENS_FILE),
            r#"{"mode":"member","token":"legacy_tok"}"#,
        )
        .unwrap();
        let store = TokenStore::new(dir.path());
        let loaded = store.load().unwrap();
        assert_eq!(loaded.mode, TargetMode::Member);
        assert_eq!(loaded.token.expose(), "legacy_tok");
        assert!(loaded.owner.is_none());
    }
}
