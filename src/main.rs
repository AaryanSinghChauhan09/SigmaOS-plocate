#![forbid(unsafe_code)]
//! sigmaos-plocate — indexed filename search (locate/updatedb).
//!
//! Commands:
//!   plocate [opts] <pattern>     search the index
//!   updatedb [--config PATH]     rebuild the index
//!   stats                        show index stats
//!
//! Options for plocate: -i (case-sensitive), -b (basename only),
//! -l N (limit), -c (count only), -d PATH / --db PATH (database).
//!
//! Database: `--db PATH` / `-d PATH`, `$SIGMAOS_PLOCATE_DB`,
//! `/var/lib/plocate/plocate.db` when writable, else
//! `$XDG_STATE_HOME/sigmaos/plocate.db`.

use plocate::{DbBuilder, IndexEntry, LocateDb, SearchQuery};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

fn fail(msg: impl std::fmt::Display) -> ExitCode {
    eprintln!("sigmaos-plocate: {msg}");
    ExitCode::FAILURE
}

const USAGE: &str = "usage:\n\
         \x20 sigmaos-plocate [--db PATH] <pattern> [-i] [-b] [-l N] [-c]\n\
         \x20 sigmaos-plocate [--db PATH] updatedb [--config PATH]\n\
         \x20 sigmaos-plocate [--db PATH] stats";

fn usage() -> ! {
    eprintln!("{USAGE}");
    std::process::exit(2);
}

fn help() -> ! {
    println!("{USAGE}");
    std::process::exit(0);
}

fn default_db() -> PathBuf {
    let varlib = PathBuf::from("/var/lib/plocate/plocate.db");
    if let Some(parent) = varlib.parent() {
        if parent.exists() {
            // writable check via metadata permissions is unreliable;
            // try creating the dir and fall back on failure
            if std::fs::create_dir_all(parent).is_ok() {
                return varlib;
            }
        }
    }
    std::env::var("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            std::env::var("HOME")
                .map(|h| PathBuf::from(h).join(".local/state"))
                .unwrap_or_else(|_| PathBuf::from("."))
        })
        .join("sigmaos/plocate.db")
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        help();
    }

    // global --db / -d extraction
    let mut db_path = std::env::var("SIGMAOS_PLOCATE_DB")
        .map(PathBuf::from)
        .unwrap_or_else(|_| default_db());
    let mut rest: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--db" || a == "-d" {
            match it.next() {
                Some(p) => db_path = PathBuf::from(p),
                None => return fail("--db requires a path"),
            }
        } else {
            rest.push(a.clone());
        }
    }
    let (cmd, rest) = match rest.split_first() {
        Some((c, sub)) => (c.as_str(), sub.to_vec()),
        None => usage(),
    };

    match cmd {
        "updatedb" => {
            let mut conf: Option<PathBuf> = None;
            let mut root: Option<PathBuf> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--config" => {
                        match rest.get(i + 1) {
                            Some(p) => conf = Some(PathBuf::from(p)),
                            None => return fail("--config requires a path"),
                        }
                        i += 2;
                    }
                    "--root" => {
                        match rest.get(i + 1) {
                            Some(p) => root = Some(PathBuf::from(p)),
                            None => return fail("--root requires a path"),
                        }
                        i += 2;
                    }
                    other => return fail(format!("unknown updatedb arg {other:?}")),
                }
            }
            let mut builder = match &conf {
                Some(p) => match DbBuilder::from_updatedb_conf(p) {
                    Ok(b) => b,
                    Err(e) => return fail(format!("cannot read {}: {e}", p.display())),
                },
                None => {
                    // prefer system config when present
                    let sys = PathBuf::from("/etc/updatedb.conf");
                    if sys.exists() {
                        match DbBuilder::from_updatedb_conf(&sys) {
                            Ok(b) => b,
                            Err(_) => DbBuilder::new(),
                        }
                    } else {
                        DbBuilder::new()
                    }
                }
            };
            if let Some(r) = root {
                builder.scan_paths = vec![r];
            }
            eprintln!("scanning {} path(s)...", builder.scan_paths.len());
            let t = Instant::now();
            let entries: Vec<IndexEntry> = builder.scan();
            let db = LocateDb::new(db_path.clone());
            db.add_all(entries);
            db.mark_built();
            if let Err(e) = db.save_to(&db_path) {
                return fail(format!("cannot write {}: {e}", db_path.display()));
            }
            println!(
                "indexed {} entries in {:.1}s -> {}",
                db.count(),
                t.elapsed().as_secs_f64(),
                db_path.display()
            );
            ExitCode::SUCCESS
        }
        "stats" => {
            let db = match LocateDb::load_from(&db_path) {
                Ok(d) => d,
                Err(e) => return fail(e),
            };
            println!("db: {}", db_path.display());
            println!("built: {}", db.is_built());
            println!("entries: {}", db.count());
            println!("est. size: {} bytes", db.size_bytes());
            ExitCode::SUCCESS
        }
        _ => {
            // plocate search: flags and pattern in any order
            let mut pattern: Option<String> = None;
            let mut query = SearchQuery::new("");
            let mut count_only = false;
            let args2: Vec<String> = std::iter::once(cmd.to_string())
                .chain(rest.iter().cloned())
                .collect();
            let mut j = 0;
            while j < args2.len() {
                match args2[j].as_str() {
                    "-i" => query = query.case_sensitive(true),
                    "-b" => query = query.basename_only(true),
                    "-c" => count_only = true,
                    "-l" => {
                        j += 1;
                        match args2.get(j).and_then(|s| s.parse::<usize>().ok()) {
                            Some(n) => query = query.limit(n),
                            None => return fail("-l requires a number"),
                        }
                    }
                    s if !s.starts_with('-') && pattern.is_none() => {
                        pattern = Some(s.to_string());
                    }
                    s if s.starts_with('-') => return fail(format!("unknown option {s}")),
                    _ => {}
                }
                j += 1;
            }
            let Some(pat) = pattern else { usage() };
            query = SearchQuery {
                pattern: pat,
                ..query
            };
            let db = match LocateDb::load_from(&db_path) {
                Ok(d) => d,
                Err(e) => return fail(e),
            };
            if !db.is_built() {
                eprintln!("database not built — run: sigmaos-plocate updatedb");
                return ExitCode::FAILURE;
            }
            if count_only {
                println!("{}", db.search(&query).len());
            } else {
                for p in db.search(&query) {
                    println!("{}", p.display());
                }
            }
            ExitCode::SUCCESS
        }
    }
}
