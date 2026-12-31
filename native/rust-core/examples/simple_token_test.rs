//! Test an Android token refresh with a local account saved by the API probe.
//!
//! Run `cargo run --example simple_token_test -- account.json`. This checks the
//! response without printing tokens or modifying the account file. Use the
//! `oauth_test` example for the initial browser sign-in.

use rust_core::api::auth::{refresh_access_token, Account};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or("expected an account path")?;
    let account: Account = serde_json::from_slice(&std::fs::read(path)?)?;
    let identity = account.identity.ok_or("account is missing its identity")?;
    let token = refresh_access_token(
        &identity.locale,
        &identity.refresh_token,
        &identity.device_serial_number,
    )
    .await?;
    if token.access_token.is_empty() {
        return Err("Amazon returned an empty access token".into());
    }
    println!(
        "Access token received, valid for {} seconds.",
        token.expires_in
    );
    Ok(())
}
