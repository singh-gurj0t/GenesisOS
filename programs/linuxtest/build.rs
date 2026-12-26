// Linked to run at a fixed address, as many ready-made Linux programs are:
// Genesis doesn't relocate a Linux program (one built to run anywhere
// relocates itself, and this one is too small to bother).
fn main() {
    println!("cargo:rustc-link-arg=--no-pie");
}
