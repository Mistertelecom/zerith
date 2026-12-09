fn main() {
    // The public key ships in the desktop crate, where the release workflow
    // and scripts/sign-update.mjs look for it.
    println!("cargo:rerun-if-changed=../zerith-desktop/update-pubkey.txt");
    println!("cargo:rerun-if-env-changed=ZERITH_UPDATE_PUBKEY");
}
