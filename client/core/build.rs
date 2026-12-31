include!("../brand/brand.rs");

fn main() {
    println!("cargo:rerun-if-changed=../brand");
    name_the_crate();
}
