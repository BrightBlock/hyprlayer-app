//! The desktop's askpass face for the GPUI tier: ssh runs it as `SSH_ASKPASS`.

fn main() {
    match hyprlayer_client::ssh::askpass_helper() {
        Some(code) => std::process::exit(code),
        None => {
            eprintln!("e2e-askpass runs only as ssh's SSH_ASKPASS");
            std::process::exit(2);
        }
    }
}
