// The migrations are embedded into the binary at compile time (sqlx::migrate!).
// This makes Cargo rebuild when a migration file is added or changed.
fn main() {
    println!("cargo:rerun-if-changed=migrations");
}
