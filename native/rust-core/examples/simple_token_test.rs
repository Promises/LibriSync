//! Test an Audible token refresh with a local account saved by the API probe.
//!
//! Run `cargo run --example simple_token_test -- account.json`. This checks the
//! response without printing tokens or modifying the account file. Use the
//! `oauth_test` example for the initial browser sign-in.

use rust_core::api::auth::Account;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os()
        .nth(1)
        .ok_or("expected an account path")?;
    let mut account: Account = serde_json::from_slice(&std::fs::read(path)?)?;
    account.refresh_tokens().await?;
    println!("Token refreshed.");
    Ok(())
}
