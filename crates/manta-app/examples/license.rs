//! Hand-issue Pro license keys.
//!   license keygen <out-dir>
//!   license issue --private <path> --email <e> --id <order id> [--issued YYYY-MM-DD] [--years N]

use chrono::{Months, NaiveDate, Utc};
use manta_app::license::{generate_keypair, issue, LicensePayload};
use std::process::exit;

const USAGE: &str = "usage: license keygen <out-dir> | license issue --private <path> --email <e> --id <order id> [--issued YYYY-MM-DD] [--years N]";

fn usage() -> ! {
    eprintln!("{USAGE}");
    exit(2)
}

fn fail(msg: impl std::fmt::Display) -> ! {
    eprintln!("error: {msg}");
    exit(1)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("keygen") if args.len() == 2 => keygen(&args[1]),
        Some("issue") => issue_cmd(&args[1..]),
        _ => usage(),
    }
}

fn keygen(dir: &str) {
    let (pkcs8, public) = generate_keypair().unwrap_or_else(|e| fail(e));
    std::fs::create_dir_all(dir).unwrap_or_else(|e| fail(e));
    let path = std::path::Path::new(dir).join("private.key");
    std::fs::write(&path, pkcs8).unwrap_or_else(|e| fail(e));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .unwrap_or_else(|e| fail(e));
    }
    let bytes: Vec<String> = public.iter().map(|b| format!("0x{b:02x}")).collect();
    println!("pub const PUBLIC_KEY: Option<[u8; 32]> = Some([{}]);", bytes.join(", "));
}

fn issue_cmd(args: &[String]) {
    let (mut private, mut email, mut id, mut issued, mut years) = (None, None, None, None, 1u32);
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let val = it.next().unwrap_or_else(|| usage());
        match flag.as_str() {
            "--private" => private = Some(val.clone()),
            "--email" => email = Some(val.clone()),
            "--id" => id = Some(val.clone()),
            "--issued" => issued = Some(val.clone()),
            "--years" => years = val.parse().unwrap_or_else(|_| usage()),
            _ => usage(),
        }
    }
    let (Some(private), Some(email), Some(id)) = (private, email, id) else { usage() };
    let issued = match issued {
        Some(s) => NaiveDate::parse_from_str(&s, "%Y-%m-%d").unwrap_or_else(|_| usage()),
        None => Utc::now().date_naive(),
    };
    let until = issued
        .checked_add_months(Months::new(years * 12))
        .unwrap_or_else(|| fail("--years out of range"));
    let pkcs8 = std::fs::read(&private).unwrap_or_else(|e| fail(format!("{private}: {e}")));
    let payload = LicensePayload {
        v: 1,
        id,
        email,
        issued: issued.to_string(),
        updates_until: until.to_string(),
    };
    println!("{}", issue(&pkcs8, &payload).unwrap_or_else(|e| fail(e)));
}
