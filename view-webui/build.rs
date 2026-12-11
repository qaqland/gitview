fn main() {
    let version = include_str!("../VERSION").trim();
    assert!(!version.is_empty(), "../VERSION is empty");

    println!("cargo:rerun-if-changed=../VERSION");
    println!("cargo:rustc-env=GITVIEW_VERSION={version}");
}
