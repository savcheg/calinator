//! Online accounts and their secrets. Passwords and sign-in tokens live in
//! the system keyring (Secret Service), never in the calendar file.

use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[cfg(not(target_os = "macos"))]
use keyring_core::api::CredentialStoreApi;
#[cfg(not(target_os = "macos"))]
use keyring_core::{Entry, Error as KeyringError};
#[cfg(not(target_os = "macos"))]
use zbus_secret_service_keyring_store::Store as SecretStore;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    /// Any CalDAV server: Fastmail, Nextcloud, Radicale…
    CalDav,
    /// iCloud: CalDAV with an app-specific password.
    ICloud,
    Google,
    /// A local folder kept in sync by vdirsyncer (`url` is the folder).
    Vdir,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::CalDav => "CalDAV",
            Kind::ICloud => "iCloud",
            Kind::Google => "Google",
            Kind::Vdir => "Local folder",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Account {
    pub id: String,
    pub kind: Kind,
    /// Shown in the app, e.g. "Fastmail" or the email address.
    pub name: String,
    /// CalDAV server address.
    pub url: String,
    pub username: String,
    /// The user's own addresses (to find their answer in invites).
    pub addresses: Vec<String>,
    pub last_sync: Option<DateTime<Utc>>,
    /// Last sync problem, in simple words; `None` when the last sync worked.
    pub error: Option<String>,
}

impl Default for Account {
    fn default() -> Self {
        Account {
            id: String::new(),
            kind: Kind::CalDav,
            name: String::new(),
            url: String::new(),
            username: String::new(),
            addresses: vec![],
            last_sync: None,
            error: None,
        }
    }
}

pub const ICLOUD_URL: &str = "https://caldav.icloud.com/";
/// Apple's page for making an app-specific password.
pub const ICLOUD_PASSWORD_PAGE: &str = "https://account.apple.com/account/manage";

// ---------------------------------------------------------------- keyring

/// Keyring service name for every secret we store.
const SERVICE: &str = "calinator";

// ---- macOS: the login keychain via the `security` tool ----------------------

#[cfg(target_os = "macos")]
pub fn set_secret(account_id: &str, value: &str) -> Result<(), String> {
    let status = std::process::Command::new("security")
        .args(["add-generic-password", "-s", SERVICE, "-a", account_id, "-w", value, "-U"])
        .status()
        .map_err(|e| format!("keychain: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("Could not save the secret to the macOS keychain.".into())
    }
}

#[cfg(target_os = "macos")]
pub fn get_secret(account_id: &str) -> Result<Option<String>, String> {
    let out = std::process::Command::new("security")
        .args(["find-generic-password", "-s", SERVICE, "-a", account_id, "-w"])
        .output()
        .map_err(|e| format!("keychain: {e}"))?;
    if out.status.success() {
        let value = String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_string();
        Ok(Some(value))
    } else {
        let msg = String::from_utf8_lossy(&out.stderr);
        if msg.contains("could not be found") || msg.contains("not found") {
            Ok(None)
        } else {
            Err(format!("keychain: {}", msg.trim()))
        }
    }
}

#[cfg(target_os = "macos")]
pub fn delete_secret(account_id: &str) -> Result<(), String> {
    let status = std::process::Command::new("security")
        .args(["delete-generic-password", "-s", SERVICE, "-a", account_id])
        .status()
        .map_err(|e| format!("keychain: {e}"))?;
    // Treat "not found" as success.
    let _ = status;
    Ok(())
}

// ---- Linux: Secret Service (D-Bus) -----------------------------------------

#[cfg(not(target_os = "macos"))]
const NO_KEYRING: &str = "No keyring found. Start gnome-keyring or KeePassXC.";

#[cfg(not(target_os = "macos"))]
static STORE: Mutex<Option<Arc<SecretStore>>> = Mutex::new(None);

#[cfg(not(target_os = "macos"))]
pub fn set_secret(account_id: &str, value: &str) -> Result<(), String> {
    match entry(account_id)?.set_password(value) {
        Err(KeyringError::Ambiguous(found)) => found.iter().try_for_each(|e| e.set_password(value)).map_err(keyring_error),
        other => other.map_err(keyring_error),
    }
}

#[cfg(not(target_os = "macos"))]
pub fn get_secret(account_id: &str) -> Result<Option<String>, String> {
    match entry(account_id)?.get_password() {
        Ok(value) => Ok(Some(value)),
        Err(KeyringError::NoEntry) => Ok(None),
        Err(KeyringError::Ambiguous(found)) => found.first().map(Entry::get_password).transpose().map_err(keyring_error),
        Err(e) => Err(keyring_error(e)),
    }
}

#[cfg(not(target_os = "macos"))]
pub fn delete_secret(account_id: &str) -> Result<(), String> {
    match entry(account_id)?.delete_credential() {
        Ok(()) | Err(KeyringError::NoEntry) => Ok(()),
        Err(KeyringError::Ambiguous(found)) => found.iter().try_for_each(Entry::delete_credential).map_err(keyring_error),
        Err(e) => Err(keyring_error(e)),
    }
}

#[cfg(not(target_os = "macos"))]
fn entry(account_id: &str) -> Result<Entry, String> {
    let store = {
        let mut slot = STORE.lock().unwrap_or_else(|e| e.into_inner());
        match slot.as_ref() {
            Some(store) => store.clone(),
            None => {
                let store = SecretStore::new().map_err(|_| NO_KEYRING.to_string())?;
                *slot = Some(store.clone());
                store
            }
        }
    };
    store.build(SERVICE, account_id, None).map_err(keyring_error)
}

#[cfg(not(target_os = "macos"))]
fn keyring_error(e: KeyringError) -> String {
    match e {
        KeyringError::NoStorageAccess(_) => "The keyring is locked. Unlock it and try again.".to_string(),
        KeyringError::PlatformFailure(e) => {
            STORE.lock().unwrap_or_else(|p| p.into_inner()).take();
            format!("Keyring error: {e}")
        }
        other => format!("Keyring error: {other}"),
    }
}
