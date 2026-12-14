use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

fn main() -> io::Result<()> {
    println!("cargo:rerun-if-env-changed=OSUDASH_EMBED_FRONTEND");
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo provides OUT_DIR"));
    let mut source = fs::File::create(output.join("frontend.rs"))?;
    if env::var_os("OSUDASH_EMBED_FRONTEND").is_none_or(|value| value != "1") {
        return writeln!(
            source,
            "fn embedded_asset(_: &str) -> Option<&'static [u8]> {{ None }}"
        );
    }
    let input = Path::new("../.output/public");
    println!("cargo:rerun-if-changed={}", input.display());
    if !input.join("index.html").is_file() {
        return Err(io::Error::other(
            "build the Nuxt static frontend into .output/public before embedding it",
        ));
    }
    let input = input.canonicalize()?;
    writeln!(
        source,
        "fn embedded_asset(name: &str) -> Option<&'static [u8]> {{ match name {{"
    )?;
    emit_assets(&mut source, &input, &input)?;
    writeln!(source, "_ => None, }} }}")
}

fn emit_assets(source: &mut fs::File, root: &Path, directory: &Path) -> io::Result<()> {
    let mut entries = fs::read_dir(directory)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let kind = entry.file_type()?;
        let path = entry.path();
        if kind.is_dir() {
            emit_assets(source, root, &path)?;
        } else if kind.is_file() {
            let name = path
                .strip_prefix(root)
                .expect("asset path is under the build root")
                .to_string_lossy()
                .replace('\\', "/");
            writeln!(
                source,
                "{name:?} => Some(include_bytes!({:?})),",
                path.to_string_lossy()
            )?;
        }
    }
    Ok(())
}
