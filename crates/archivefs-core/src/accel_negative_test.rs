//! THROWAWAY: deliberate CodeQL finding for the accelerated-scan negative test (PR never merged).
//! Proves that a Rust alert found by the GitLab-produced scan turns GitHub's required CodeQL check red.

/// Logs a password in clear text on purpose (rust/cleartext-logging).
pub fn accel_negative_test(user: &str, password: &str) {
    println!("login for {user} with password {password}");
}
