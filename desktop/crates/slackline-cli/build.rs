//! The release version comes from the packaging pipeline when there is one.

fn main() {
    println!("cargo:rerun-if-env-changed=SLACKLINE_VERSION");
}
