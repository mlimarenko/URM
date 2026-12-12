use std::io::{self, Write as _};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let document = urm_api::openapi().to_pretty_json()?;
    io::stdout().write_all(document.as_bytes())?;
    io::stdout().write_all(b"\n")?;
    Ok(())
}
