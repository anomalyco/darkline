//! Only an explicit local action can load vendor middleware. The certificate and key
//! share CKA_ID on the same token. No private attributes leave the device.

use super::{Algorithm, Identity, Key, Result};
use cryptoki::{
    context::{CInitializeArgs, CInitializeFlags, Pkcs11},
    mechanism::Mechanism,
    object::{Attribute, AttributeType, ObjectClass},
    session::{Session, UserType},
    slot::Slot,
    types::AuthPin,
};
use cryptoki_sys::{CK_C_Sign, CK_FUNCTION_LIST, CK_ULONG, CKR_OK};
use std::{path::Path, sync::Arc};

// Keep the module loaded until the last session has closed.
struct Module {
    context: Pkcs11,
    sign: CK_C_Sign,
    _library: cryptoki_sys::Pkcs11,
}

impl Module {
    fn open(path: &Path) -> Result<Arc<Self>> {
        if !path.is_absolute() || !path.is_file() {
            return Err("choose a trusted PKCS#11 library by its absolute path".into());
        }
        let path = path.canonicalize()?;
        // cryptoki's single-part sign() always reinitializes the operation. For per-use
        // authentication we need just C_Sign after C_SignInit and CKU_CONTEXT_SPECIFIC.
        // SAFETY: the user selected the native driver. Retain its library for the entire
        // lifetime of the entry point obtained from its standard function table.
        let library = unsafe { cryptoki_sys::Pkcs11::new(&path)? };
        let get = library.C_GetFunctionList.as_ref().map_err(|_| "missing PKCS#11 function list")?;
        let mut table: *mut CK_FUNCTION_LIST = std::ptr::null_mut();
        if unsafe { get(&mut table) } != CKR_OK || table.is_null() {
            return Err("invalid PKCS#11 function list".into());
        }
        let sign = unsafe { (*table).C_Sign };
        let context = Pkcs11::new(path)?;
        context.initialize(CInitializeArgs::new(CInitializeFlags::OS_LOCKING_OK))?;
        Ok(Arc::new(Self { context, sign, _library: library }))
    }

    fn sign_authenticated(&self, session: &Session, data: &mut [u8]) -> Result<Vec<u8>> {
        let sign = self.sign.ok_or("token does not support signing")?;
        // RSA up to 8192 bits and both supported EC curves fit in 1024 bytes.
        let mut out = vec![0; 1024];
        let mut len = out.len() as CK_ULONG;
        // SAFETY: session is open, authenticated and initialized. Both buffers live
        // through the call and their lengths are supplied in bytes.
        let status = unsafe { sign(session.handle(), data.as_mut_ptr(), data.len() as CK_ULONG, out.as_mut_ptr(), &mut len) };
        if status != CKR_OK || len as usize > out.len() {
            return Err(format!("token refused signing ({status:#x})").into());
        }
        out.truncate(len as usize);
        Ok(out)
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        let _ = self.context.clone().finalize();
    }
}

struct TokenKey {
    module: Arc<Module>,
    slot: Slot,
    serial: String,
    id: Vec<u8>,
    cert: Vec<u8>,
}

pub(super) fn open(path: &Path) -> Result<Vec<Identity>> {
    let module = Module::open(path)?;
    let mut ids = vec![];
    for slot in module.context.get_slots_with_token()? {
        let info = module.context.get_token_info(slot)?;
        if !info.token_initialized() {
            continue;
        }
        let session = module.context.open_ro_session(slot)?;
        let mut issuers = vec![];
        let first = ids.len();
        for object in session.find_objects(&[Attribute::Class(ObjectClass::CERTIFICATE)])? {
            let Ok(attrs) = session.get_attributes(object, &[AttributeType::Id, AttributeType::Value]) else { continue };
            let Some(Attribute::Value(der)) = attrs.iter().find(|a| matches!(a, Attribute::Value(_))) else { continue };
            let Some(Attribute::Id(id)) = attrs.iter().find(|a| matches!(a, Attribute::Id(_))) else {
                issuers.push(der.clone());
                continue;
            };
            let key = TokenKey { module: module.clone(), slot, serial: info.serial_number().into(), id: id.clone(), cert: der.clone() };
            if !id.is_empty()
                && let Ok(mut identity) = Identity::new(der, key)
            {
                identity.needs_pin = info.login_required() && !info.protected_authentication_path();
                identity.token = Some(format!("{} ({})", info.label(), info.serial_number()));
                ids.push(identity);
            } else {
                issuers.push(der.clone());
            }
        }
        for identity in &mut ids[first..] {
            while issuers.iter().any(|der| identity.add_issuer(der)) {}
        }
    }
    Ok(ids)
}

impl Key for TokenKey {
    fn sign(&self, algorithm: Algorithm, digest: &[u8], pin: Option<&str>) -> Result<Vec<u8>> {
        let session = self.module.context.open_ro_session(self.slot)?;
        let info = self.module.context.get_token_info(self.slot)?;
        let certs = session.find_objects(&[Attribute::Class(ObjectClass::CERTIFICATE), Attribute::Id(self.id.clone())])?;
        if info.serial_number() != self.serial
            || !certs.iter().any(|cert| {
                session
                    .get_attributes(*cert, &[AttributeType::Value])
                    .is_ok_and(|a| matches!(a.as_slice(), [Attribute::Value(v)] if v == &self.cert))
            })
        {
            return Err("the selected token changed".into());
        }
        let pin = if info.protected_authentication_path() { None } else { pin.map(|s| AuthPin::from(s.to_owned())) };
        if info.login_required() {
            if !info.protected_authentication_path() && pin.is_none() {
                return Err("this token requires a PIN".into());
            }
            session.login(UserType::User, pin.as_ref())?;
        }
        let keys =
            session.find_objects(&[Attribute::Class(ObjectClass::PRIVATE_KEY), Attribute::Id(self.id.clone()), Attribute::Sign(true)])?;
        let [key] = keys.as_slice() else {
            return Err("expected one signing key matching this certificate on the token".into());
        };
        let (mechanism, mut input) = match algorithm {
            Algorithm::Rsa => {
                // CKM_RSA_PKCS applies padding itself and expects a SHA-256 DigestInfo.
                let mut input = hex::decode("3031300d060960864801650304020105000420")?;
                input.extend_from_slice(digest);
                (Mechanism::RsaPkcs, input)
            }
            _ => (Mechanism::Ecdsa, digest.to_vec()),
        };
        let per_use = session
            .get_attributes(*key, &[AttributeType::AlwaysAuthenticate])
            .is_ok_and(|attrs| attrs.contains(&Attribute::AlwaysAuthenticate(true)));
        let signature = if per_use {
            session.sign_init(&mechanism, *key)?;
            session.login(UserType::ContextSpecific, pin.as_ref())?;
            self.module.sign_authenticated(&session, &mut input)?
        } else {
            session.sign(&mechanism, *key, &input)?
        };
        algorithm.encode_signature(signature)
    }
}
