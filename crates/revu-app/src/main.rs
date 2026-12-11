use anyhow::{Context, Result, bail};
use revu_app::Options;

fn main() -> Result<()> {
    let mut options = Options { dir: ".".into(), ..Options::default() };
    let mut args = std::env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--base" | "--head" | "--theme") => {
                let value = args
                    .next()
                    .context("missing option value")?
                    .into_string()
                    .map_err(|_| anyhow::anyhow!("option value must be UTF-8"))?;
                match arg.to_str().unwrap() {
                    "--base" => options.base = Some(value),
                    "--head" => options.head = Some(value),
                    _ => options.theme = Some(value),
                }
            }
            Some("--tour") => options.tour = true,
            Some("--split") => options.split = true,
            Some("-h" | "--help") => {
                println!(
                    "Use revu [FOLDER] [--base REF] [--head REF] [--tour] [--split] [--theme THEME]"
                );
                return Ok(());
            }
            Some(flag) if flag.starts_with('-') => bail!("unknown option `{flag}`"),
            _ => options.dir = arg.into(),
        }
    }
    revu_app::run(options)
}
