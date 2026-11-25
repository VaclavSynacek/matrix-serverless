use argon2::{Argon2, PasswordHasher, password_hash::SaltString};
use std::io::{self, Read};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut password = String::new();
    io::stdin().read_to_string(&mut password)?;
    let password = password.trim_end_matches(['\r', '\n']);
    let min = if std::env::args().nth(1).as_deref() == Some("--test-only") { 1 } else { 16 };
    if password.len() < min || password.len() > 512 {
        return Err("test password must be 16–512 bytes".into());
    }
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|err| io::Error::other(err.to_string()))?;
    let salt = SaltString::encode_b64(&bytes).map_err(|err| io::Error::other(err.to_string()))?;
    let hash = Argon2::default().hash_password(password.as_bytes(), &salt)
        .map_err(|err| io::Error::other(err.to_string()))?;
    println!("{hash}");
    Ok(())
}
