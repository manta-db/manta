//! Hand-issue Pro license keys.
//!   license keygen <out-dir>
//!   license issue --private <path> --email <e> --id <order id> [--issued YYYY-MM-DD] [--years N]

use chrono::{Months, NaiveDate, Utc};
use manta_app::license::{generate_keypair, issue, verify_with, LicensePayload};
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
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true); // never overwrite: that would invalidate every sold key
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    let mut file = opts
        .open(&path)
        .unwrap_or_else(|e| fail(format!("{}: {e}", path.display())));
    std::io::Write::write_all(&mut file, &pkcs8).unwrap_or_else(|e| fail(e));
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
    let out_of_range = || -> ! {
        eprintln!("--years out of range");
        exit(2)
    };
    let until = years
        .checked_mul(12)
        .and_then(|m| issued.checked_add_months(Months::new(m)))
        .unwrap_or_else(|| out_of_range());
    let pkcs8 = std::fs::read(&private).unwrap_or_else(|e| fail(format!("{private}: {e}")));
    let payload = LicensePayload {
        v: 1,
        id,
        email,
        issued: issued.to_string(),
        updates_until: until.to_string(),
    };
    let key = issue(&pkcs8, &payload).unwrap_or_else(|e| fail(e));
    match manta_app::license::PUBLIC_KEY {
        Some(pk) => {
            if verify_with(&pk, &key).is_err() {
                fail("issued key does not verify against the app's PUBLIC_KEY — wrong private.key?");
            }
        }
        None => eprintln!("warning: PUBLIC_KEY is not set; the key could not be checked against the app"),
    }
    println!("{key}");
    eprintln!("note: hand-issued keys must also be inserted into the manta-license D1 `licenses` table to activate against billing.mantadb.dev");
}
