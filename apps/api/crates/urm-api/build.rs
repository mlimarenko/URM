fn main() {
    // sqlx::migrate! tracks embedded files, but Cargo must also see additions and
    // removals in the migration directory when reusing compiled crate artifacts.
    println!("cargo::rerun-if-changed=migrations");
}
