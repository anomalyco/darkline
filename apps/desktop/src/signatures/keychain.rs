//! Session storage for cloud signing providers: the OS keychain holds only the session token
//! (the refresh token when issued, otherwise the access token), never PIN, OTP, SAD, client secret
//! or a plaintext file. A keychain failure leaves the session in memory for this run only.

use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::sync::Mutex;
#[cfg(any(test, feature = "test-keychain"))]
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};
use zeroize::{Zeroize, Zeroizing};

const MAX_SECRET_BYTES: usize = 16 * 1024;
const MAX_CLIENT_ID_BYTES: usize = 1024;
const MAX_TOKEN_ENDPOINT_BYTES: usize = 2048;
const WIRE_VERSION: u8 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeychainError {
    Unavailable,
    TooLarge,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StoredAuthMethod {
    Browser,
    Client,
    Token,
}

pub(crate) struct StoredSession {
    pub method: StoredAuthMethod,
    pub client_id: Option<String>,
    pub refresh_token: Option<Zeroizing<String>>,
    pub access_token: Option<Zeroizing<String>>,
    pub token_endpoint: Option<String>,
}

impl fmt::Debug for StoredSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredSession")
            .field("method", &self.method)
            .field("client_id", &self.client_id)
            .field("token_endpoint", &self.token_endpoint)
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field(
                "access_token",
                &self.access_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

impl StoredSession {
    /// A browser OAuth session: prefer the refresh token, storing only the access token when no
    /// refresh token was issued.
    #[allow(dead_code)]
    pub(crate) fn browser(
        client_id: String,
        token_endpoint: Option<String>,
        refresh_token: Option<Zeroizing<String>>,
        access_token: Zeroizing<String>,
    ) -> Option<Self> {
        let client_id = Some(client_id).filter(|id| !id.trim().is_empty());
        let has_refresh = refresh_token
            .as_ref()
            .is_some_and(|token| !token.trim().is_empty());
        let token_endpoint =
            token_endpoint.filter(|endpoint| validate_token_endpoint(endpoint).is_ok());
        if has_refresh
            && client_id.is_some()
            && let Some(token_endpoint) = token_endpoint
        {
            return Some(Self {
                method: StoredAuthMethod::Browser,
                client_id,
                refresh_token,
                access_token: None,
                token_endpoint: Some(token_endpoint),
            });
        }
        if access_token.trim().is_empty() {
            return None;
        }
        Some(Self {
            method: StoredAuthMethod::Browser,
            client_id,
            refresh_token: None,
            access_token: Some(access_token),
            token_endpoint: None,
        })
    }

    /// A client-credentials session: only the access token is stored (never the client secret or
    /// a refresh token).
    #[allow(dead_code)]
    pub(crate) fn client(client_id: String, access_token: Zeroizing<String>) -> Option<Self> {
        if access_token.trim().is_empty() {
            return None;
        }
        let client_id = Some(client_id).filter(|id| !id.trim().is_empty());
        Some(Self {
            method: StoredAuthMethod::Client,
            client_id,
            refresh_token: None,
            access_token: Some(access_token),
            token_endpoint: None,
        })
    }

    /// A manually entered token: only the access token is stored.
    #[allow(dead_code)]
    pub(crate) fn token(access_token: Zeroizing<String>) -> Option<Self> {
        if access_token.trim().is_empty() {
            return None;
        }
        Some(Self {
            method: StoredAuthMethod::Token,
            client_id: None,
            refresh_token: None,
            access_token: Some(access_token),
            token_endpoint: None,
        })
    }

    pub(crate) fn encode(&self) -> Result<Zeroizing<Vec<u8>>, KeychainError> {
        if let Some(client_id) = &self.client_id {
            validate_client_id(client_id)?;
        }
        if let Some(endpoint) = &self.token_endpoint {
            validate_token_endpoint(endpoint)?;
        }
        let client_id = self.client_id.clone().filter(|id| !id.trim().is_empty());
        let oversized = |token: &Option<Zeroizing<String>>| {
            token
                .as_ref()
                .is_some_and(|token| token.len() > MAX_SECRET_BYTES)
        };
        let non_empty = |token: &Option<Zeroizing<String>>| {
            token.as_ref().is_some_and(|token| !token.trim().is_empty())
        };

        let wire = match self.method {
            StoredAuthMethod::Browser => {
                if non_empty(&self.refresh_token) {
                    if client_id.is_none()
                        || self.access_token.is_some()
                        || self.token_endpoint.is_none()
                    {
                        return Err(KeychainError::Failed);
                    }
                    if oversized(&self.refresh_token) {
                        return Err(KeychainError::TooLarge);
                    }
                    WireSession {
                        v: WIRE_VERSION,
                        method: StoredAuthMethod::Browser,
                        client_id,
                        refresh_token: self.refresh_token.as_deref().cloned(),
                        access_token: None,
                        token_endpoint: self.token_endpoint.clone(),
                    }
                } else if non_empty(&self.access_token) {
                    if self.token_endpoint.is_some() {
                        return Err(KeychainError::Failed);
                    }
                    if oversized(&self.access_token) {
                        return Err(KeychainError::TooLarge);
                    }
                    WireSession {
                        v: WIRE_VERSION,
                        method: StoredAuthMethod::Browser,
                        client_id,
                        refresh_token: None,
                        access_token: self.access_token.as_deref().cloned(),
                        token_endpoint: None,
                    }
                } else {
                    return Err(KeychainError::Failed);
                }
            }
            StoredAuthMethod::Client => {
                if self.refresh_token.is_some()
                    || self.token_endpoint.is_some()
                    || !non_empty(&self.access_token)
                {
                    return Err(KeychainError::Failed);
                }
                if oversized(&self.access_token) {
                    return Err(KeychainError::TooLarge);
                }
                WireSession {
                    v: WIRE_VERSION,
                    method: StoredAuthMethod::Client,
                    client_id,
                    refresh_token: None,
                    access_token: self.access_token.as_deref().cloned(),
                    token_endpoint: None,
                }
            }
            StoredAuthMethod::Token => {
                if self.refresh_token.is_some()
                    || self.client_id.is_some()
                    || self.token_endpoint.is_some()
                    || !non_empty(&self.access_token)
                {
                    return Err(KeychainError::Failed);
                }
                if oversized(&self.access_token) {
                    return Err(KeychainError::TooLarge);
                }
                WireSession {
                    v: WIRE_VERSION,
                    method: StoredAuthMethod::Token,
                    client_id: None,
                    refresh_token: None,
                    access_token: self.access_token.as_deref().cloned(),
                    token_endpoint: None,
                }
            }
        };
        let bytes = Zeroizing::new(serde_json::to_vec(&wire).map_err(|_| KeychainError::Failed)?);
        if bytes.len() > MAX_SECRET_BYTES {
            return Err(KeychainError::TooLarge);
        }
        Ok(bytes)
    }

    pub(crate) fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > MAX_SECRET_BYTES {
            return None;
        }
        let mut wire: WireSession = serde_json::from_slice(bytes).ok()?;
        if wire.v != WIRE_VERSION {
            return None;
        }
        if let Some(client_id) = &wire.client_id {
            validate_client_id(client_id).ok()?;
        }
        if let Some(endpoint) = &wire.token_endpoint {
            validate_token_endpoint(endpoint).ok()?;
        }
        if wire
            .refresh_token
            .as_ref()
            .is_some_and(|token| token.trim().is_empty())
        {
            return None;
        }
        if wire
            .access_token
            .as_ref()
            .is_some_and(|token| token.trim().is_empty())
        {
            return None;
        }
        match wire.method {
            StoredAuthMethod::Browser => match (&wire.refresh_token, &wire.access_token) {
                (Some(_), None) => {
                    if wire
                        .client_id
                        .as_deref()
                        .is_none_or(|id| id.trim().is_empty())
                        || wire.token_endpoint.is_none()
                    {
                        return None;
                    }
                }
                (None, Some(_)) => {
                    if wire.token_endpoint.is_some() {
                        return None;
                    }
                }
                _ => return None,
            },
            StoredAuthMethod::Client => {
                if wire.refresh_token.is_some()
                    || wire.access_token.is_none()
                    || wire.token_endpoint.is_some()
                {
                    return None;
                }
            }
            StoredAuthMethod::Token => {
                if wire.refresh_token.is_some()
                    || wire.client_id.is_some()
                    || wire.access_token.is_none()
                    || wire.token_endpoint.is_some()
                {
                    return None;
                }
            }
        }
        Some(Self {
            method: wire.method,
            client_id: wire.client_id.take(),
            refresh_token: wire.refresh_token.take().map(Zeroizing::new),
            access_token: wire.access_token.take().map(Zeroizing::new),
            token_endpoint: wire.token_endpoint.take(),
        })
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct WireSession {
    v: u8,
    method: StoredAuthMethod,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    access_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    token_endpoint: Option<String>,
}

impl Drop for WireSession {
    fn drop(&mut self) {
        if let Some(token) = &mut self.refresh_token {
            token.zeroize();
        }
        if let Some(token) = &mut self.access_token {
            token.zeroize();
        }
    }
}

fn validate_client_id(client_id: &str) -> Result<(), KeychainError> {
    if client_id.len() > MAX_CLIENT_ID_BYTES || client_id.chars().any(char::is_control) {
        return Err(KeychainError::Failed);
    }
    Ok(())
}

fn validate_token_endpoint(url: &str) -> Result<(), KeychainError> {
    if url.len() > MAX_TOKEN_ENDPOINT_BYTES || url.chars().any(char::is_control) {
        return Err(KeychainError::Failed);
    }
    if reader_ops::edit::certificate::csc::validate_https_url(url, false).is_err() {
        return Err(KeychainError::Failed);
    }
    Ok(())
}

pub(crate) fn service_name() -> String {
    format!("{}.csc", crate::brand::BUNDLE_ID)
}

fn item_label() -> String {
    format!("{} cloud signing session", crate::brand::NAME)
}

/// The keychain account for a provider URL: SHA-256 of the normalized CSC base URL, in lowercase
/// hexadecimal. Invalid, insecure or credential-bearing URLs have no account.
pub(crate) fn account_key(raw_url: &str) -> Option<String> {
    use std::fmt::Write as _;
    let url = reader_ops::edit::certificate::csc::normalize_csc_base(raw_url, false).ok()?;
    let digest = Sha256::digest(url.as_str().as_bytes());
    let mut key = String::with_capacity(64);
    for byte in digest.iter() {
        let _ = write!(key, "{byte:02x}");
    }
    Some(key)
}

pub trait SecretStore: Send + Sync {
    fn get(
        &self,
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainError>;
    fn set(
        &self,
        service: &str,
        account: &str,
        label: &str,
        secret: &[u8],
    ) -> Result<(), KeychainError>;
    fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError>;
}

#[cfg(any(test, feature = "test-keychain"))]
static OVERRIDE: RwLock<Option<Arc<dyn SecretStore>>> = RwLock::new(None);

#[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
use platform::OsKeychain;
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
use platform::UnavailableStore as OsKeychain;

fn active_store() -> Arc<dyn SecretStore> {
    #[cfg(any(test, feature = "test-keychain"))]
    {
        let guard = OVERRIDE.read().unwrap_or_else(|error| error.into_inner());
        if let Some(store) = guard.as_ref() {
            return Arc::clone(store);
        }
    }
    Arc::new(OsKeychain)
}

#[cfg(any(test, feature = "test-keychain"))]
fn has_override() -> bool {
    OVERRIDE
        .read()
        .unwrap_or_else(|error| error.into_inner())
        .is_some()
}

static OP_LOCK: Mutex<()> = Mutex::new(());
static EPOCHS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

fn epoch_for(account: &str) -> u64 {
    let guard = EPOCHS.lock().unwrap_or_else(|error| error.into_inner());
    guard
        .as_ref()
        .and_then(|epochs| epochs.get(account).copied())
        .unwrap_or(0)
}

fn bump_epoch(account: &str) -> u64 {
    let mut guard = EPOCHS.lock().unwrap_or_else(|error| error.into_inner());
    let epoch = guard
        .get_or_insert_with(HashMap::new)
        .entry(account.to_owned())
        .or_insert(0);
    *epoch = epoch.wrapping_add(1);
    *epoch
}

fn load_from(
    store: &dyn SecretStore,
    raw_url: &str,
) -> Result<Option<StoredSession>, KeychainError> {
    let Some(account) = account_key(raw_url) else {
        return Ok(None);
    };
    let service = service_name();
    let Some(bytes) = store.get(&service, &account)? else {
        return Ok(None);
    };
    let Some(session) = StoredSession::decode(&bytes) else {
        let _ = store.delete(&service, &account);
        return Ok(None);
    };
    Ok(Some(session))
}

#[cfg(any(test, feature = "test-keychain"))]
fn save_to(
    store: &dyn SecretStore,
    raw_url: &str,
    session: &StoredSession,
) -> Result<(), KeychainError> {
    let account = account_key(raw_url).ok_or(KeychainError::Failed)?;
    let service = service_name();
    let bytes = session.encode()?;
    store.set(&service, &account, &item_label(), &bytes)
}

#[cfg(test)]
fn delete_from(store: &dyn SecretStore, raw_url: &str) -> Result<(), KeychainError> {
    let Some(account) = account_key(raw_url) else {
        return Ok(());
    };
    let service = service_name();
    store.delete(&service, &account)
}

pub(crate) fn load_session(raw_url: &str) -> Result<Option<StoredSession>, KeychainError> {
    let _guard = OP_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    load_from(active_store().as_ref(), raw_url)
}

pub(crate) fn session_epoch(raw_url: &str) -> u64 {
    account_key(raw_url).map_or(0, |account| epoch_for(&account))
}

pub(crate) fn save_session_if(
    raw_url: &str,
    session: &StoredSession,
    expected_epoch: u64,
    cancel: &AtomicBool,
) -> Result<Option<u64>, KeychainError> {
    let account = account_key(raw_url).ok_or(KeychainError::Failed)?;
    let bytes = session.encode()?;
    let service = service_name();
    let _guard = OP_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    if cancel.load(Ordering::Acquire) || epoch_for(&account) != expected_epoch {
        return Ok(None);
    }
    active_store().set(&service, &account, &item_label(), &bytes)?;
    Ok(Some(bump_epoch(&account)))
}

pub(crate) fn delete_session_if_best_effort(
    raw_url: &str,
    expected_epoch: u64,
    cancel: &AtomicBool,
) {
    let Some(account) = account_key(raw_url) else {
        return;
    };
    let service = service_name();
    let _guard = OP_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    if cancel.load(Ordering::Acquire) || epoch_for(&account) != expected_epoch {
        return;
    }
    bump_epoch(&account);
    if let Err(e) = active_store().delete(&service, &account) {
        tracing::warn!("couldn't remove saved cloud signing session: {e:?}");
    }
}

fn delete_session_at_epoch(account: &str, del_epoch: u64) {
    let service = service_name();
    let _guard = OP_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    if epoch_for(account) != del_epoch {
        return;
    }
    if let Err(e) = active_store().delete(&service, account) {
        tracing::warn!("couldn't remove saved cloud signing session: {e:?}");
    }
}

pub(crate) fn delete_session_async(raw_url: &str) {
    let Some(account) = account_key(raw_url) else {
        return;
    };
    let del_epoch = bump_epoch(&account);
    #[cfg(any(test, feature = "test-keychain"))]
    if has_override() {
        delete_session_at_epoch(&account, del_epoch);
        return;
    }
    let fallback = account.clone();
    if crate::background::spawn("keychain-delete", move || {
        delete_session_at_epoch(&account, del_epoch)
    })
    .is_err()
    {
        delete_session_at_epoch(&fallback, del_epoch);
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod platform {
    use super::{KeychainError, SecretStore};
    use core_foundation_sys::base::{
        CFGetTypeID, CFIndex, CFRelease, CFTypeRef, OSStatus, kCFAllocatorDefault,
    };
    use core_foundation_sys::data::{
        CFDataCreate, CFDataGetBytePtr, CFDataGetLength, CFDataGetTypeID, CFDataRef,
    };
    use core_foundation_sys::dictionary::{
        CFDictionaryCreate, CFDictionaryRef, kCFTypeDictionaryKeyCallBacks,
        kCFTypeDictionaryValueCallBacks,
    };
    use core_foundation_sys::number::{kCFBooleanFalse, kCFBooleanTrue};
    use core_foundation_sys::string::{CFStringCreateWithBytes, kCFStringEncodingUTF8};
    use security_framework_sys::access_control::kSecAttrAccessibleWhenUnlockedThisDeviceOnly;
    use security_framework_sys::base::{errSecDuplicateItem, errSecItemNotFound, errSecSuccess};
    use security_framework_sys::item::{
        kSecAttrAccount, kSecAttrLabel, kSecAttrService, kSecAttrSynchronizable, kSecClass,
        kSecClassGenericPassword, kSecMatchLimit, kSecReturnData, kSecValueData,
    };
    use security_framework_sys::keychain_item::{
        SecItemAdd, SecItemCopyMatching, SecItemDelete, SecItemUpdate,
    };
    use zeroize::Zeroizing;

    pub(super) struct OsKeychain;

    /// Query attributes on the default (file-based) keychain without kSecUseDataProtectionKeychain.
    /// kSecAttrSynchronizable = false prevents iCloud sync, and
    /// kSecAttrAccessibleWhenUnlockedThisDeviceOnly requests availability only while this device
    /// is unlocked.
    struct CfGuard(CFTypeRef);

    impl CfGuard {
        fn new(ptr: CFTypeRef) -> Option<Self> {
            (!ptr.is_null()).then_some(Self(ptr))
        }

        fn ptr(&self) -> CFTypeRef {
            self.0
        }
    }

    impl Drop for CfGuard {
        fn drop(&mut self) {
            unsafe { CFRelease(self.0) };
        }
    }

    fn cf_string(value: &str) -> Option<CfGuard> {
        let ptr = unsafe {
            CFStringCreateWithBytes(
                kCFAllocatorDefault,
                value.as_ptr(),
                value.len() as CFIndex,
                kCFStringEncodingUTF8,
                0,
            )
        };
        CfGuard::new(ptr as CFTypeRef)
    }

    fn cf_data(bytes: &[u8]) -> Option<CfGuard> {
        let ptr =
            unsafe { CFDataCreate(kCFAllocatorDefault, bytes.as_ptr(), bytes.len() as CFIndex) };
        CfGuard::new(ptr as CFTypeRef)
    }

    fn dictionary(keys: &[CFTypeRef], values: &[CFTypeRef]) -> Option<CfGuard> {
        let ptr = unsafe {
            CFDictionaryCreate(
                kCFAllocatorDefault,
                keys.as_ptr(),
                values.as_ptr(),
                keys.len() as CFIndex,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            )
        };
        CfGuard::new(ptr as CFTypeRef)
    }

    fn match_query(service: &str, account: &str) -> Option<CfGuard> {
        let service = cf_string(service)?;
        let account = cf_string(account)?;
        let keys = unsafe {
            [
                kSecClass as CFTypeRef,
                kSecAttrService as CFTypeRef,
                kSecAttrAccount as CFTypeRef,
                kSecAttrSynchronizable as CFTypeRef,
            ]
        };
        let values = unsafe {
            [
                kSecClassGenericPassword as CFTypeRef,
                service.ptr(),
                account.ptr(),
                kCFBooleanFalse as CFTypeRef,
            ]
        };
        dictionary(&keys, &values)
    }

    // Some security-framework-sys versions omit these constants; declare the ones this build needs.
    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecAttrAccessible: CFTypeRef;
        static kSecMatchLimitOne: CFTypeRef;
    }

    const ERR_SEC_INTERACTION_NOT_ALLOWED: OSStatus = -25308;
    const ERR_SEC_USER_CANCELED: OSStatus = -128;
    const ERR_SEC_AUTH_FAILED: OSStatus = -25293;
    const ERR_SEC_NOT_AVAILABLE: OSStatus = -25291;
    const ERR_SEC_NO_SUCH_KEYCHAIN: OSStatus = -25294;

    fn map_status(status: OSStatus) -> KeychainError {
        match status {
            ERR_SEC_INTERACTION_NOT_ALLOWED
            | ERR_SEC_USER_CANCELED
            | ERR_SEC_AUTH_FAILED
            | ERR_SEC_NOT_AVAILABLE
            | ERR_SEC_NO_SUCH_KEYCHAIN => KeychainError::Unavailable,
            _ => KeychainError::Failed,
        }
    }

    impl SecretStore for OsKeychain {
        fn get(
            &self,
            service: &str,
            account: &str,
        ) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainError> {
            let service_cf = cf_string(service).ok_or(KeychainError::Failed)?;
            let account_cf = cf_string(account).ok_or(KeychainError::Failed)?;
            let match_limit_one = unsafe { kSecMatchLimitOne };
            let keys = unsafe {
                [
                    kSecClass as CFTypeRef,
                    kSecAttrService as CFTypeRef,
                    kSecAttrAccount as CFTypeRef,
                    kSecAttrSynchronizable as CFTypeRef,
                    kSecReturnData as CFTypeRef,
                    kSecMatchLimit as CFTypeRef,
                ]
            };
            let values = unsafe {
                [
                    kSecClassGenericPassword as CFTypeRef,
                    service_cf.ptr(),
                    account_cf.ptr(),
                    kCFBooleanFalse as CFTypeRef,
                    kCFBooleanTrue as CFTypeRef,
                    match_limit_one,
                ]
            };
            let query = dictionary(&keys, &values).ok_or(KeychainError::Failed)?;
            let mut out: CFTypeRef = std::ptr::null();
            let status = unsafe { SecItemCopyMatching(query.ptr() as CFDictionaryRef, &mut out) };
            if status == errSecItemNotFound {
                return Ok(None);
            }
            if status != errSecSuccess {
                return Err(map_status(status));
            }
            let out = CfGuard::new(out).ok_or(KeychainError::Failed)?;
            let is_data = unsafe { CFGetTypeID(out.ptr()) == CFDataGetTypeID() };
            if !is_data {
                return Err(KeychainError::Failed);
            }
            let data = out.ptr() as CFDataRef;
            let len = unsafe { CFDataGetLength(data) };
            if len < 0 {
                return Err(KeychainError::Failed);
            }
            if len == 0 {
                return Ok(Some(Zeroizing::new(Vec::new())));
            }
            let ptr = unsafe { CFDataGetBytePtr(data) };
            if ptr.is_null() {
                return Err(KeychainError::Failed);
            }
            let bytes = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
            Ok(Some(Zeroizing::new(bytes.to_vec())))
        }

        fn set(
            &self,
            service: &str,
            account: &str,
            label: &str,
            secret: &[u8],
        ) -> Result<(), KeychainError> {
            let service_cf = cf_string(service).ok_or(KeychainError::Failed)?;
            let account_cf = cf_string(account).ok_or(KeychainError::Failed)?;
            let label_cf = cf_string(label).ok_or(KeychainError::Failed)?;
            let data_cf = cf_data(secret).ok_or(KeychainError::Failed)?;
            let accessible_key = unsafe { kSecAttrAccessible };
            let accessible_value =
                unsafe { kSecAttrAccessibleWhenUnlockedThisDeviceOnly as CFTypeRef };
            let keys = unsafe {
                [
                    kSecClass as CFTypeRef,
                    kSecAttrService as CFTypeRef,
                    kSecAttrAccount as CFTypeRef,
                    kSecAttrLabel as CFTypeRef,
                    kSecAttrSynchronizable as CFTypeRef,
                    accessible_key,
                    kSecValueData as CFTypeRef,
                ]
            };
            let values = unsafe {
                [
                    kSecClassGenericPassword as CFTypeRef,
                    service_cf.ptr(),
                    account_cf.ptr(),
                    label_cf.ptr(),
                    kCFBooleanFalse as CFTypeRef,
                    accessible_value,
                    data_cf.ptr(),
                ]
            };
            let item = dictionary(&keys, &values).ok_or(KeychainError::Failed)?;
            let status = unsafe { SecItemAdd(item.ptr() as CFDictionaryRef, std::ptr::null_mut()) };
            if status == errSecSuccess {
                return Ok(());
            }
            if status != errSecDuplicateItem {
                return Err(map_status(status));
            }
            let query = match_query(service, account).ok_or(KeychainError::Failed)?;
            let update_keys = unsafe { [kSecValueData as CFTypeRef, kSecAttrLabel as CFTypeRef] };
            let update_values = [data_cf.ptr(), label_cf.ptr()];
            let update = dictionary(&update_keys, &update_values).ok_or(KeychainError::Failed)?;
            let status = unsafe {
                SecItemUpdate(
                    query.ptr() as CFDictionaryRef,
                    update.ptr() as CFDictionaryRef,
                )
            };
            if status == errSecSuccess {
                Ok(())
            } else {
                Err(map_status(status))
            }
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            let query = match_query(service, account).ok_or(KeychainError::Failed)?;
            let status = unsafe { SecItemDelete(query.ptr() as CFDictionaryRef) };
            if status == errSecSuccess || status == errSecItemNotFound {
                Ok(())
            } else {
                Err(map_status(status))
            }
        }
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod platform {
    use super::{KeychainError, SecretStore};
    use core::ffi::c_void;
    use std::ptr;
    use windows_sys::Win32::Foundation::{
        ERROR_ACCESS_DENIED, ERROR_NO_SUCH_LOGON_SESSION, ERROR_NOT_FOUND, GetLastError,
    };
    use windows_sys::Win32::Security::Credentials::{
        CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
        CredDeleteW, CredFree, CredReadW, CredWriteW,
    };
    use zeroize::{Zeroize, Zeroizing};

    pub(super) struct OsKeychain;

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn target_name(service: &str, account: &str) -> Vec<u16> {
        wide(&format!("{service}/{account}"))
    }

    struct CredGuard(*mut CREDENTIALW);

    impl Drop for CredGuard {
        fn drop(&mut self) {
            unsafe { CredFree(self.0 as *const c_void) };
        }
    }

    fn last_error() -> u32 {
        unsafe { GetLastError() }
    }

    fn map_error(error: u32) -> KeychainError {
        match error {
            ERROR_NO_SUCH_LOGON_SESSION | ERROR_ACCESS_DENIED => KeychainError::Unavailable,
            _ => KeychainError::Failed,
        }
    }

    impl SecretStore for OsKeychain {
        fn get(
            &self,
            service: &str,
            account: &str,
        ) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainError> {
            let target = target_name(service, account);
            let mut raw: *mut CREDENTIALW = ptr::null_mut();
            let ok = unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw) };
            if ok == 0 {
                let error = last_error();
                return if error == ERROR_NOT_FOUND {
                    Ok(None)
                } else {
                    Err(map_error(error))
                };
            }
            if raw.is_null() {
                return Err(KeychainError::Failed);
            }
            let guard = CredGuard(raw);
            let credential = unsafe { &*guard.0 };
            let size = credential.CredentialBlobSize as usize;
            if size == 0 {
                return Ok(Some(Zeroizing::new(Vec::new())));
            }
            if credential.CredentialBlob.is_null() {
                return Err(KeychainError::Failed);
            }
            let bytes = unsafe { std::slice::from_raw_parts(credential.CredentialBlob, size) };
            let copy = Zeroizing::new(bytes.to_vec());
            // Wipe the credential manager's heap copy before CredFree releases it.
            unsafe { std::slice::from_raw_parts_mut(credential.CredentialBlob, size) }.zeroize();
            Ok(Some(copy))
        }

        fn set(
            &self,
            service: &str,
            account: &str,
            label: &str,
            secret: &[u8],
        ) -> Result<(), KeychainError> {
            if secret.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
                return Err(KeychainError::TooLarge);
            }
            let mut target = target_name(service, account);
            let mut comment = wide(label);
            let mut blob = Zeroizing::new(secret.to_vec());
            let credential = CREDENTIALW {
                Type: CRED_TYPE_GENERIC,
                TargetName: target.as_mut_ptr(),
                Comment: comment.as_mut_ptr(),
                CredentialBlobSize: blob.len() as u32,
                CredentialBlob: if blob.is_empty() {
                    ptr::null_mut()
                } else {
                    blob.as_mut_ptr()
                },
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                ..Default::default()
            };
            let ok = unsafe { CredWriteW(&credential, 0) };
            if ok != 0 {
                Ok(())
            } else {
                Err(map_error(last_error()))
            }
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            let target = target_name(service, account);
            let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
            if ok != 0 {
                return Ok(());
            }
            let error = last_error();
            if error == ERROR_NOT_FOUND {
                Ok(())
            } else {
                Err(map_error(error))
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::{KeychainError, SecretStore};
    use std::collections::HashMap;
    use zbus::fdo;
    use zbus::{Connection, OwnedObjectPath, OwnedVariant, Proxy, Variant};
    use zeroize::{Zeroize, Zeroizing};

    const SECRETS_SERVICE: &str = "org.freedesktop.secrets";
    const SECRETS_PATH: &str = "/org/freedesktop/secrets";
    const SERVICE_IFACE: &str = "org.freedesktop.Secret.Service";
    const COLLECTION_IFACE: &str = "org.freedesktop.Secret.Collection";
    const ITEM_IFACE: &str = "org.freedesktop.Secret.Item";
    const SESSION_IFACE: &str = "org.freedesktop.Secret.Session";
    const DBUS_SERVICE: &str = "org.freedesktop.DBus";
    const DBUS_PATH: &str = "/org/freedesktop/DBus";
    const DBUS_IFACE: &str = "org.freedesktop.DBus";
    const DBUS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

    pub(super) struct OsKeychain;

    async fn session_connection() -> Result<Connection, KeychainError> {
        zbus::connection::Builder::session()
            .method_timeout(DBUS_TIMEOUT)
            .build()
            .await
            .map_err(map_error)
    }

    fn map_error(error: zbus::Error) -> KeychainError {
        map_error_ref(&error)
    }

    fn map_error_ref(error: &zbus::Error) -> KeychainError {
        match error {
            zbus::Error::InputOutput(_) | zbus::Error::Address(_) => KeychainError::Unavailable,
            zbus::Error::FDO(inner) => match &**inner {
                fdo::Error::ServiceUnknown(_)
                | fdo::Error::NameHasNoOwner(_)
                | fdo::Error::UnknownMethod(_)
                | fdo::Error::UnknownInterface(_)
                | fdo::Error::UnknownObject(_)
                | fdo::Error::NotSupported(_)
                | fdo::Error::IOError(_) => KeychainError::Unavailable,
                fdo::Error::ZBus(inner) => map_error_ref(inner),
                _ => KeychainError::Failed,
            },
            zbus::Error::MethodError(name, ..) => {
                let name = name.as_str();
                if name.contains("IsLocked")
                    || name.contains("NoSession")
                    || name.contains("ServiceUnknown")
                    || name.contains("NameHasNoOwner")
                    || name.contains("UnknownMethod")
                    || name.contains("UnknownInterface")
                    || name.contains("UnknownObject")
                    || name.contains("NotSupported")
                {
                    KeychainError::Unavailable
                } else {
                    KeychainError::Failed
                }
            }
            _ => KeychainError::Failed,
        }
    }

    fn attributes<'a>(service: &'a str, account: &'a str) -> HashMap<&'a str, &'a str> {
        let mut attrs = HashMap::new();
        attrs.insert("service", service);
        attrs.insert("account", account);
        attrs
    }

    /// Open a plain session on the user's private local Unix session bus: the transport needs no
    /// extra crypto crate, the secret service encrypts items at rest, and nothing falls back to a
    /// plaintext file on disk.
    async fn open_session(service: &Proxy<'_>) -> Result<OwnedObjectPath, KeychainError> {
        let input = Variant::from("");
        let (output, session): (OwnedVariant, OwnedObjectPath) = service
            .call("OpenSession", &("plain", input))
            .await
            .map_err(map_error)?;
        drop(output);
        Ok(session)
    }

    async fn close_session(conn: &Connection, session: &OwnedObjectPath) {
        let _ = conn
            .call_method(
                Some(SECRETS_SERVICE),
                session.as_str(),
                Some(SESSION_IFACE),
                "Close",
                &(),
            )
            .await;
    }

    async fn get_async(
        service: &str,
        account: &str,
    ) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainError> {
        let conn = session_connection().await?;
        let proxy = Proxy::new(&conn, SECRETS_SERVICE, SECRETS_PATH, SERVICE_IFACE)
            .await
            .map_err(map_error)?;
        let attrs = attributes(service, account);
        let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = proxy
            .call("SearchItems", &(attrs,))
            .await
            .map_err(map_error)?;
        if unlocked.is_empty() && locked.is_empty() {
            return Ok(None);
        }
        let Some(path) = unlocked.first().cloned() else {
            return Err(KeychainError::Unavailable);
        };
        let session = open_session(&proxy).await?;
        let result: Result<Zeroizing<Vec<u8>>, KeychainError> = async {
            let item = Proxy::new(&conn, SECRETS_SERVICE, path.as_str(), ITEM_IFACE)
                .await
                .map_err(map_error)?;
            let (_, mut params, value, _content_type): (OwnedObjectPath, Vec<u8>, Vec<u8>, String) =
                item.call("GetSecret", &(session.clone(),))
                    .await
                    .map_err(map_error)?;
            params.zeroize();
            Ok(Zeroizing::new(value))
        }
        .await;
        close_session(&conn, &session).await;
        result.map(Some)
    }

    async fn set_async(
        service: &str,
        account: &str,
        label: &str,
        secret: &[u8],
    ) -> Result<(), KeychainError> {
        let conn = session_connection().await?;
        let proxy = Proxy::new(&conn, SECRETS_SERVICE, SECRETS_PATH, SERVICE_IFACE)
            .await
            .map_err(map_error)?;
        let collection_path: OwnedObjectPath = proxy
            .call("ReadAlias", &("default",))
            .await
            .map_err(map_error)?;
        if collection_path.as_str() == "/" {
            return Err(KeychainError::Unavailable);
        }
        let session = open_session(&proxy).await?;
        let result: Result<(), KeychainError> = async {
            let collection = Proxy::new(
                &conn,
                SECRETS_SERVICE,
                collection_path.as_str(),
                COLLECTION_IFACE,
            )
            .await
            .map_err(map_error)?;
            let attrs = attributes(service, account);
            let mut props: HashMap<&str, Variant> = HashMap::new();
            props.insert("org.freedesktop.Secret.Item.Label", Variant::from(label));
            props.insert(
                "org.freedesktop.Secret.Item.Attributes",
                Variant::from(attrs),
            );
            let mut secret_tuple = (
                session.clone(),
                Vec::<u8>::new(),
                secret.to_vec(),
                "application/json",
            );
            let call = collection
                .call::<_, _, (OwnedObjectPath, OwnedObjectPath)>(
                    "CreateItem",
                    &(&props, &secret_tuple, true),
                )
                .await;
            secret_tuple.2.zeroize();
            let (item, prompt) = call.map_err(map_error)?;
            if prompt.as_str() != "/" {
                return Err(KeychainError::Unavailable);
            }
            if item.as_str() == "/" {
                return Err(KeychainError::Failed);
            }
            Ok(())
        }
        .await;
        close_session(&conn, &session).await;
        result
    }

    async fn delete_async(service: &str, account: &str) -> Result<(), KeychainError> {
        let conn = session_connection().await?;
        let bus = Proxy::new(&conn, DBUS_SERVICE, DBUS_PATH, DBUS_IFACE)
            .await
            .map_err(map_error)?;
        let running: bool = bus
            .call("NameHasOwner", &(SECRETS_SERVICE,))
            .await
            .map_err(map_error)?;
        if !running {
            let activatable: Vec<String> = bus
                .call("ListActivatableNames", &())
                .await
                .map_err(map_error)?;
            if !activatable.iter().any(|name| name == SECRETS_SERVICE) {
                return Ok(());
            }
        }
        let proxy = Proxy::new(&conn, SECRETS_SERVICE, SECRETS_PATH, SERVICE_IFACE)
            .await
            .map_err(map_error)?;
        let attrs = attributes(service, account);
        let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = proxy
            .call("SearchItems", &(attrs,))
            .await
            .map_err(map_error)?;
        let mut unavailable = false;
        let mut failed = false;
        for path in unlocked.into_iter().chain(locked) {
            let item = match Proxy::new(&conn, SECRETS_SERVICE, path.as_str(), ITEM_IFACE).await {
                Ok(item) => item,
                Err(e) => {
                    if map_error(e) == KeychainError::Unavailable {
                        unavailable = true;
                    } else {
                        failed = true;
                    }
                    continue;
                }
            };
            match item.call::<_, _, OwnedObjectPath>("Delete", &()).await {
                Ok(prompt) => {
                    if prompt.as_str() != "/" {
                        unavailable = true;
                    }
                }
                Err(e) => {
                    if map_error(e) == KeychainError::Unavailable {
                        unavailable = true;
                    } else {
                        failed = true;
                    }
                }
            }
        }
        if unavailable {
            Err(KeychainError::Unavailable)
        } else if failed {
            Err(KeychainError::Failed)
        } else {
            Ok(())
        }
    }

    impl SecretStore for OsKeychain {
        fn get(
            &self,
            service: &str,
            account: &str,
        ) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainError> {
            zbus::block_on(get_async(service, account))
        }

        fn set(
            &self,
            service: &str,
            account: &str,
            label: &str,
            secret: &[u8],
        ) -> Result<(), KeychainError> {
            zbus::block_on(set_async(service, account, label, secret))
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            zbus::block_on(delete_async(service, account))
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod platform {
    use super::{KeychainError, SecretStore};
    use zeroize::Zeroizing;

    /// There is no supported OS credential store on this platform (for example the browser build):
    /// sessions stay in memory only and there is never a plaintext file fallback.
    pub(super) struct UnavailableStore;

    impl SecretStore for UnavailableStore {
        fn get(
            &self,
            _service: &str,
            _account: &str,
        ) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainError> {
            Err(KeychainError::Unavailable)
        }

        fn set(
            &self,
            _service: &str,
            _account: &str,
            _label: &str,
            _secret: &[u8],
        ) -> Result<(), KeychainError> {
            Err(KeychainError::Unavailable)
        }

        fn delete(&self, _service: &str, _account: &str) -> Result<(), KeychainError> {
            Err(KeychainError::Unavailable)
        }
    }
}

#[cfg(any(test, feature = "test-keychain"))]
#[allow(dead_code)]
pub mod testing {
    use super::{
        KeychainError, OVERRIDE, SecretStore, StoredSession, account_key, save_to, service_name,
    };
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use zeroize::Zeroizing;

    struct Entry {
        #[allow(dead_code)]
        label: String,
        secret: Zeroizing<Vec<u8>>,
    }

    struct State {
        entries: HashMap<(String, String), Entry>,
        unavailable: bool,
        ignore_delete: bool,
        ignore_update: bool,
    }

    pub struct MemoryKeychain {
        state: Mutex<State>,
    }

    impl MemoryKeychain {
        pub fn new() -> Self {
            Self {
                state: Mutex::new(State {
                    entries: HashMap::new(),
                    unavailable: false,
                    ignore_delete: false,
                    ignore_update: false,
                }),
            }
        }

        pub fn set_unavailable(&self, unavailable: bool) {
            if let Ok(mut state) = self.state.lock() {
                state.unavailable = unavailable;
            }
        }

        pub fn set_ignore_delete(&self, ignore: bool) {
            if let Ok(mut state) = self.state.lock() {
                state.ignore_delete = ignore;
            }
        }

        pub fn set_ignore_update(&self, ignore: bool) {
            if let Ok(mut state) = self.state.lock() {
                state.ignore_update = ignore;
            }
        }

        pub fn len(&self) -> usize {
            self.state.lock().map_or(0, |state| state.entries.len())
        }

        pub fn is_empty(&self) -> bool {
            self.len() == 0
        }

        pub fn contains_url(&self, raw_url: &str) -> bool {
            self.get_json(raw_url).is_some()
        }

        pub fn get_json(&self, raw_url: &str) -> Option<String> {
            let account = account_key(raw_url)?;
            let state = self.state.lock().ok()?;
            let entry = state.entries.get(&(service_name(), account))?;
            String::from_utf8(entry.secret.to_vec()).ok()
        }

        pub fn seed_token(&self, raw_url: &str, access_token: &str) {
            if let Some(session) = StoredSession::token(Zeroizing::new(access_token.to_owned())) {
                let _ = save_to(self, raw_url, &session);
            }
        }

        pub fn seed_browser_refresh(
            &self,
            raw_url: &str,
            client_id: &str,
            token_endpoint: &str,
            refresh_token: &str,
        ) {
            if let Some(session) = StoredSession::browser(
                client_id.to_owned(),
                Some(token_endpoint.to_owned()),
                Some(Zeroizing::new(refresh_token.to_owned())),
                Zeroizing::new(String::new()),
            ) {
                let _ = save_to(self, raw_url, &session);
            }
        }

        pub fn clear(&self) {
            if let Ok(mut state) = self.state.lock() {
                state.entries.clear();
            }
        }
    }

    impl Default for MemoryKeychain {
        fn default() -> Self {
            Self::new()
        }
    }

    impl SecretStore for MemoryKeychain {
        fn get(
            &self,
            service: &str,
            account: &str,
        ) -> Result<Option<Zeroizing<Vec<u8>>>, KeychainError> {
            let state = self.state.lock().map_err(|_| KeychainError::Failed)?;
            if state.unavailable {
                return Err(KeychainError::Unavailable);
            }
            Ok(state
                .entries
                .get(&(service.to_owned(), account.to_owned()))
                .map(|entry| Zeroizing::new(entry.secret.to_vec())))
        }

        fn set(
            &self,
            service: &str,
            account: &str,
            label: &str,
            secret: &[u8],
        ) -> Result<(), KeychainError> {
            let mut state = self.state.lock().map_err(|_| KeychainError::Failed)?;
            if state.unavailable {
                return Err(KeychainError::Unavailable);
            }
            let key = (service.to_owned(), account.to_owned());
            if state.ignore_update && state.entries.contains_key(&key) {
                return Ok(());
            }
            state.entries.insert(
                key,
                Entry {
                    label: label.to_owned(),
                    secret: Zeroizing::new(secret.to_vec()),
                },
            );
            Ok(())
        }

        fn delete(&self, service: &str, account: &str) -> Result<(), KeychainError> {
            let mut state = self.state.lock().map_err(|_| KeychainError::Failed)?;
            if state.unavailable {
                return Err(KeychainError::Unavailable);
            }
            if state.ignore_delete {
                return Ok(());
            }
            state
                .entries
                .remove(&(service.to_owned(), account.to_owned()));
            Ok(())
        }
    }

    pub fn ensure_memory() {
        let mut guard = OVERRIDE.write().unwrap_or_else(|error| error.into_inner());
        if guard.is_none() {
            *guard = Some(Arc::new(MemoryKeychain::new()));
        }
    }

    pub fn reset_memory() -> Arc<MemoryKeychain> {
        let memory = Arc::new(MemoryKeychain::new());
        let mut guard = OVERRIDE.write().unwrap_or_else(|error| error.into_inner());
        *guard = Some(memory.clone());
        memory
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_key_canonicalizes_and_rejects_invalid() {
        let variants = [
            "https://Example.COM:443",
            "https://example.com/",
            "https://example.com/csc/v2",
            "https://example.com/csc/v2/",
        ];
        let first = account_key(variants[0]).expect("valid https URL");
        assert_eq!(first.len(), 64);
        assert!(
            first
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        );
        for url in variants {
            assert_eq!(account_key(url).as_deref(), Some(first.as_str()), "{url:?}");
        }
        for other in [
            account_key("https://other.example.com").unwrap(),
            account_key("https://example.com:8443").unwrap(),
            account_key("https://example.com/prefix").unwrap(),
        ] {
            assert_ne!(other, first);
        }
        for invalid in [
            "http://example.com",
            "https://user:pass@example.com",
            "https://example.com?a=1",
            "",
        ] {
            assert_eq!(account_key(invalid), None, "{invalid:?}");
        }
    }

    #[test]
    fn session_payload_invariants_and_redacted_debug() {
        let browser_refresh = StoredSession::browser(
            "client-id".into(),
            Some("https://example.com/oauth2/token".into()),
            Some(Zeroizing::new("refresh-secret".into())),
            Zeroizing::new("access-secret".into()),
        )
        .expect("browser session");
        assert_eq!(browser_refresh.method, StoredAuthMethod::Browser);
        assert_eq!(
            browser_refresh.refresh_token.as_deref().map(String::as_str),
            Some("refresh-secret")
        );
        assert!(browser_refresh.access_token.is_none());
        assert_eq!(
            browser_refresh.token_endpoint.as_deref(),
            Some("https://example.com/oauth2/token")
        );
        let json = String::from_utf8(browser_refresh.encode().unwrap().to_vec()).unwrap();
        assert!(json.contains("refresh-secret"));
        assert!(!json.contains("access-secret"));
        assert!(json.contains("https://example.com/oauth2/token"));
        let decoded = StoredSession::decode(json.as_bytes()).expect("decodes");
        assert_eq!(decoded.method, StoredAuthMethod::Browser);
        assert_eq!(decoded.client_id.as_deref(), Some("client-id"));
        assert_eq!(
            decoded.refresh_token.as_deref().map(String::as_str),
            Some("refresh-secret")
        );
        assert!(decoded.access_token.is_none());
        assert_eq!(
            decoded.token_endpoint.as_deref(),
            Some("https://example.com/oauth2/token")
        );

        let browser_access = StoredSession::browser(
            "client-id".into(),
            None,
            None,
            Zeroizing::new("access-secret".into()),
        )
        .expect("browser access");
        let json = String::from_utf8(browser_access.encode().unwrap().to_vec()).unwrap();
        assert!(!json.contains("refresh_token"));
        assert!(!json.contains("token_endpoint"));
        let decoded = StoredSession::decode(json.as_bytes()).expect("decodes");
        assert_eq!(
            decoded.access_token.as_deref().map(String::as_str),
            Some("access-secret")
        );
        assert!(decoded.refresh_token.is_none());
        assert!(decoded.token_endpoint.is_none());

        assert!(
            StoredSession::browser(
                "client-id".into(),
                None,
                Some(Zeroizing::new("refresh-secret".into())),
                Zeroizing::new(String::new()),
            )
            .is_none()
        );
        let fallback = StoredSession::browser(
            "client-id".into(),
            Some("http://insecure.example.com/token".into()),
            Some(Zeroizing::new("refresh-secret".into())),
            Zeroizing::new("access-secret".into()),
        )
        .expect("falls back to the access token");
        assert!(fallback.refresh_token.is_none());
        assert!(fallback.token_endpoint.is_none());
        assert_eq!(
            fallback.access_token.as_deref().map(String::as_str),
            Some("access-secret")
        );
        let missing_endpoint = StoredSession {
            method: StoredAuthMethod::Browser,
            client_id: Some("client-id".into()),
            refresh_token: Some(Zeroizing::new("refresh-secret".into())),
            access_token: None,
            token_endpoint: None,
        };
        assert!(matches!(
            missing_endpoint.encode(),
            Err(KeychainError::Failed)
        ));

        let client =
            StoredSession::client("client-id".into(), Zeroizing::new("client-access".into()))
                .expect("client session");
        let json = String::from_utf8(client.encode().unwrap().to_vec()).unwrap();
        assert!(json.contains("client-access"));
        assert!(!json.contains("refresh_token"));
        assert!(!json.contains("client_secret"));
        let decoded = StoredSession::decode(json.as_bytes()).expect("decodes");
        assert_eq!(
            decoded.access_token.as_deref().map(String::as_str),
            Some("client-access")
        );
        assert!(decoded.refresh_token.is_none());

        let token =
            StoredSession::token(Zeroizing::new("manual-token".into())).expect("token session");
        let json = String::from_utf8(token.encode().unwrap().to_vec()).unwrap();
        assert!(json.contains("manual-token"));
        assert!(!json.contains("refresh_token"));
        assert!(!json.contains("client_id"));
        let decoded = StoredSession::decode(json.as_bytes()).expect("decodes");
        assert_eq!(
            decoded.access_token.as_deref().map(String::as_str),
            Some("manual-token")
        );
        assert!(decoded.client_id.is_none());

        for session in [&browser_refresh, &client, &token] {
            let debug = format!("{session:?}");
            assert!(debug.contains("[REDACTED]"));
            assert!(!debug.contains("secret"));
            assert!(!debug.contains("manual-token"));
        }

        let oversized =
            StoredSession::token(Zeroizing::new("a".repeat(MAX_SECRET_BYTES + 1))).expect("token");
        assert!(matches!(oversized.encode(), Err(KeychainError::TooLarge)));

        let memory = testing::MemoryKeychain::new();
        let url = "https://example.com";
        let service = service_name();
        let account = account_key(url).unwrap();
        for corrupt in [
            &b"not json"[..],
            &b"{\"v\":2,\"method\":\"token\",\"access_token\":\"abc\"}"[..],
            &b"{\"v\":1,\"method\":\"browser\",\"client_id\":\"client-id\",\"refresh_token\":\"refresh-secret\"}"[..],
        ] {
            memory
                .set(&service, &account, &item_label(), corrupt)
                .unwrap();
            assert!(load_from(&memory, url).unwrap().is_none());
            assert!(!memory.contains_url(url));
        }
    }

    #[test]
    fn memory_store_round_trip_unavailable_and_delete() {
        let memory = testing::MemoryKeychain::new();
        let url = "https://example.com/csc/v2";
        let first = StoredSession::token(Zeroizing::new("first-token".into())).unwrap();
        save_to(&memory, url, &first).unwrap();
        assert_eq!(memory.len(), 1);
        assert!(memory.contains_url(url));
        let loaded = load_from(&memory, url).unwrap().unwrap();
        assert_eq!(
            loaded.access_token.as_deref().map(String::as_str),
            Some("first-token")
        );

        let rotated = StoredSession::browser(
            "client-id".into(),
            Some("https://example.com/oauth2/token".into()),
            Some(Zeroizing::new("refresh-one".into())),
            Zeroizing::new("ignored-access".into()),
        )
        .unwrap();
        save_to(&memory, url, &rotated).unwrap();
        assert_eq!(memory.len(), 1);
        let loaded = load_from(&memory, url).unwrap().unwrap();
        assert_eq!(
            loaded.refresh_token.as_deref().map(String::as_str),
            Some("refresh-one")
        );
        assert!(loaded.access_token.is_none());
        assert!(memory.get_json(url).unwrap().contains("refresh-one"));

        memory.set_unavailable(true);
        assert_eq!(
            memory.set(
                &service_name(),
                &account_key(url).unwrap(),
                "label",
                b"replacement"
            ),
            Err(KeychainError::Unavailable)
        );
        assert!(matches!(
            load_from(&memory, url),
            Err(KeychainError::Unavailable)
        ));
        assert!(matches!(
            delete_from(&memory, url),
            Err(KeychainError::Unavailable)
        ));
        memory.set_unavailable(false);
        let loaded = load_from(&memory, url).unwrap().unwrap();
        assert_eq!(
            loaded.refresh_token.as_deref().map(String::as_str),
            Some("refresh-one")
        );

        delete_from(&memory, url).unwrap();
        assert!(load_from(&memory, url).unwrap().is_none());
        assert!(!memory.contains_url(url));
        assert!(memory.is_empty());
        delete_from(&memory, url).unwrap();
    }

    #[test]
    fn os_keychain_round_trip_opt_in() {
        if std::env::var_os("READER_TEST_OS_KEYCHAIN").is_none() {
            return;
        }
        let store = OsKeychain;
        let service = format!("{}.test", service_name());
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let account = format!("test-{}-{stamp}", std::process::id());
        let _ = store.delete(&service, &account);
        store
            .set(&service, &account, "test label", b"first-secret")
            .unwrap();
        assert_eq!(
            store
                .get(&service, &account)
                .unwrap()
                .as_deref()
                .map(Vec::as_slice),
            Some(&b"first-secret"[..])
        );
        store
            .set(&service, &account, "test label", b"rotated-secret")
            .unwrap();
        assert_eq!(
            store
                .get(&service, &account)
                .unwrap()
                .as_deref()
                .map(Vec::as_slice),
            Some(&b"rotated-secret"[..])
        );
        store.delete(&service, &account).unwrap();
        assert!(store.get(&service, &account).unwrap().is_none());
        store.delete(&service, &account).unwrap();
    }

    #[test]
    fn save_session_if_respects_cancel_and_delete_epoch() {
        let memory = testing::reset_memory();
        let url = "https://epoch-test.invalid";
        let account = account_key(url).unwrap();
        let session = StoredSession::token(Zeroizing::new("epoch-token".into())).unwrap();
        let cancel = AtomicBool::new(false);
        let cancelled = AtomicBool::new(true);

        let epoch = session_epoch(url);
        assert_eq!(save_session_if(url, &session, epoch, &cancelled), Ok(None));
        assert!(memory.is_empty());

        let saved = save_session_if(url, &session, epoch, &cancel)
            .unwrap()
            .expect("first save succeeds");
        assert_eq!(saved, epoch + 1);
        assert!(memory.contains_url(url));

        // A synchronous epoch bump from a delete invalidates an in-flight save.
        let stale = session_epoch(url);
        let del_epoch = bump_epoch(&account);
        assert_eq!(del_epoch, stale + 1);
        assert_eq!(save_session_if(url, &session, stale, &cancel), Ok(None));
        assert!(memory.contains_url(url));

        delete_session_if_best_effort(url, del_epoch, &cancel);
        assert!(!memory.contains_url(url));
        assert_eq!(save_session_if(url, &session, stale, &cancel), Ok(None));
        assert!(!memory.contains_url(url));

        let current = session_epoch(url);
        save_session_if(url, &session, current, &cancel).unwrap();
        assert!(memory.contains_url(url));
        delete_session_async(url);
        assert!(!memory.contains_url(url));
        assert_eq!(save_session_if(url, &session, current, &cancel), Ok(None));
        assert!(!memory.contains_url(url));
    }
}
