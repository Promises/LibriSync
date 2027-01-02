//! OAuth Authentication Test Tool
//!
//! This tool helps test the OAuth flow by:
//! 1. Generating an authorization URL
//! 2. Accepting the callback URL after login
//! 3. Exchanging the code for tokens
//!
//! Usage:
//! ```bash
//! cargo run --example oauth_test
//! ```

use rust_core::api::auth::{
    exchange_authorization_code, generate_authorization_url, generate_device_serial,
    parse_authorization_callback, sign_in_redirect_uri, Locale, OAuthState, PkceChallenge,
};
use std::io::{self, Write};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("\n🔐 Audible OAuth Authentication Test Tool\n");

    // Step 1: Generate device serial
    let device_serial = generate_device_serial();
    println!("📱 Generated device serial\n");

    // Step 2: Select locale
    println!("📍 Select your Audible region:");
    println!("  1. United States (us)");
    println!("  2. United Kingdom (uk)");
    println!("  3. Germany (de)");
    println!("  4. France (fr)");
    println!("  5. Canada (ca)");
    print!("\nEnter number [1]: ");
    io::stdout().flush()?;

    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let locale = match input.trim() {
        "2" => Locale::uk(),
        "3" => Locale::de(),
        "4" => Locale::fr(),
        "5" => Locale::ca(),
        _ => Locale::us(),
    };

    println!(
        "✓ Using locale: {} ({})\n",
        locale.name, locale.country_code
    );

    // Step 3: Generate PKCE and OAuth URL
    let pkce = PkceChallenge::generate()?;
    let state = OAuthState::generate();

    println!("🔑 PKCE verifier generated");
    println!("🎲 OAuth state generated\n");

    let auth_url = generate_authorization_url(&locale, &device_serial, &pkce, &state)?;

    println!("{}", "=".repeat(80));
    println!("📋 STEP 1: Copy this URL and open it in your browser:");
    println!("{}", "=".repeat(80));
    println!("\n{}\n", auth_url);
    println!("{}", "=".repeat(80));
    println!("\n📝 Instructions:");
    println!("  1. Copy the URL above");
    println!("  2. Open it in your browser");
    println!("  3. Log in with your Audible account");
    println!("  4. After login, you'll be redirected to /ap/maplanding");
    println!("  5. Copy the ENTIRE URL from the address bar\n");

    // Step 4: Wait for callback URL
    print!("📥 Paste the callback URL here and press Enter:\n> ");
    io::stdout().flush()?;

    let mut callback_url = String::new();
    io::stdin().read_line(&mut callback_url)?;
    let callback_url = callback_url.trim();

    if callback_url.is_empty() {
        println!("❌ No callback URL provided. Exiting.");
        return Ok(());
    }

    println!("\n🔍 Parsing callback URL...");

    // Step 5: Parse authorization code
    match parse_authorization_callback(callback_url) {
        Ok(auth_code) => {
            println!("✅ Authorization code parsed\n");

            // Step 6: Exchange code for tokens
            println!("🔄 Exchanging authorization code for tokens...\n");

            match exchange_authorization_code(&locale, &auth_code, &device_serial, &pkce).await {
                Ok(tokens) => {
                    println!("\n🎉 SUCCESS! Authentication Complete!\n");
                    println!("{}", "=".repeat(80));
                    println!(
                        "Access Token: {}",
                        if tokens.bearer.access_token.is_empty() {
                            "missing"
                        } else {
                            "received"
                        }
                    );
                    println!(
                        "Refresh Token: {}",
                        if tokens.bearer.refresh_token.is_empty() {
                            "missing"
                        } else {
                            "received"
                        }
                    );
                    println!("Expires In: {} seconds", tokens.bearer.expires_in);
                    println!("{}", "=".repeat(80));
                    println!("Registered device type: {}", tokens.device_info.device_type);
                }
                Err(e) => {
                    println!("\n❌ Token Exchange Failed!");
                    println!("Error: {:?}\n", e);
                }
            }
        }
        Err(e) => {
            println!("\n❌ Failed to Parse Callback URL!");
            println!("Error: {:?}\n", e);
            println!("Expected format:");
            println!(
                "  {}?...&openid.oa2.authorization_code=XXXXX",
                sign_in_redirect_uri(&locale, &device_serial)?
            );
        }
    }

    Ok(())
}
