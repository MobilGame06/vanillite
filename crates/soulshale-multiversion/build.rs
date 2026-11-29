//! Extracts the pinned Vanilla data (cached per machine) and generates the tables into
//! `OUT_DIR`; see `soulshale_datagen::build`.

fn main() {
    soulshale_datagen::build::multiversion();
}
