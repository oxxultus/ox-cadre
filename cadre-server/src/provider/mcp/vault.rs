//! One Keychain key per Cadre profile. Files can be rotated atomically without a Keychain
//! prompt for every token, and the authenticated filename binds each grant to its scope.
use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};

#[cfg(not(test))]
fn material(path: &Path, create: bool) -> Result<Vec<u8>> {
    use security_framework::passwords::{get_generic_password, set_generic_password};
    const SERVICE: &str = "com.oxxultus.cadre.mcp";
    let dir = path.parent().context("Missing profile")?.canonicalize()?;
    let account = format!("{:x}", Sha256::digest(dir.as_os_str().as_encoded_bytes()));
    // OAuth refresh and settings writes can be the first save in the same profile.
    static ACCESS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = ACCESS.lock().unwrap_or_else(|err| err.into_inner());
    match get_generic_password(SERVICE, &account) {
        Ok(key) => Ok(key),
        Err(error) if create && error.code() == -25300 => {
            let mut key = vec![0; 32];
            SystemRandom::new()
                .fill(&mut key)
                .map_err(|_| anyhow::anyhow!("Cannot generate MCP key"))?;
            set_generic_password(SERVICE, &account, &key)?;
            Ok(key)
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
fn material(_: &Path, _: bool) -> Result<Vec<u8>> {
    static KEY: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    Ok(KEY
        .get_or_init(|| {
            let mut key = [0; 32];
            SystemRandom::new().fill(&mut key).unwrap();
            key
        })
        .to_vec())
}

fn key(path: &Path, create: bool) -> Result<aead::LessSafeKey> {
    let mut bytes = material(path, create)?;
    let key = aead::UnboundKey::new(&aead::AES_256_GCM, &bytes);
    bytes.fill(0);
    Ok(aead::LessSafeKey::new(key.map_err(|_| {
        anyhow::anyhow!("Invalid MCP Keychain item")
    })?))
}

fn scope(path: &Path) -> Result<aead::Aad<&[u8]>> {
    Ok(aead::Aad::from(
        path.file_name()
            .context("Missing filename")?
            .as_encoded_bytes(),
    ))
}

pub(super) fn save(path: &Path, value: &Value) -> Result<()> {
    let mut bytes = serde_json::to_vec(value)?;
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| anyhow::anyhow!("Cannot generate MCP nonce"))?;
    key(path, true)?
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            scope(path)?,
            &mut bytes,
        )
        .map_err(|_| anyhow::anyhow!("Cannot seal MCP credentials"))?;
    crate::settings::save(
        path,
        &json!({"cadreKeychain":1,"nonce":STANDARD.encode(nonce),"sealed":STANDARD.encode(bytes)}),
    )
}

pub(super) fn read(path: &Path, initial: Value) -> Result<Value> {
    if !path.try_exists()? {
        return Ok(initial);
    }
    let data = crate::settings::read(path, Value::Null)?;
    if data.get("cadreKeychain").is_none() {
        ensure!(data.is_object(), "Invalid legacy MCP credentials");
        save(path, &data)?;
        return Ok(data);
    }
    ensure!(data["cadreKeychain"] == 1, "Unsupported MCP vault");
    let nonce = STANDARD.decode(required(&data, "nonce")?)?;
    let mut bytes = STANDARD.decode(required(&data, "sealed")?)?;
    let nonce = aead::Nonce::try_assume_unique_for_key(&nonce)
        .map_err(|_| anyhow::anyhow!("Invalid MCP nonce"))?;
    let plain = key(path, false)?
        .open_in_place(nonce, scope(path)?, &mut bytes)
        .map_err(|_| anyhow::anyhow!("Cannot open MCP credentials"))?;
    Ok(serde_json::from_slice(plain)?)
}
