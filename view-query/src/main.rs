use std::{
    io::{self, Write},
    path::PathBuf,
    time::Instant,
};

use getopts::Options;
use view_query::{
    Connection, HistoryPage, LogPath, QueryError, Rev, get_repository, head_ref, open_read_only,
    path_log, resolve_rev, root_log,
};

const USAGE: &str =
    "Usage: view-query -t DB [-n N] [-r REV] [-a AFTER] [-N] [-T] [-R RUNS] NAME [-- PATH]";

struct Args {
    database: Option<PathBuf>,
    limit: usize,
    rev: Option<String>,
    after: Option<String>,
    by_name: bool,
    timing: bool,
    runs: usize,
    repo: String,
    path: Option<String>,
}

/// `None` when `-h` or `--help` already answered.
fn parse_args(
    raw: impl IntoIterator<Item = std::ffi::OsString>,
) -> Result<Option<Args>, Box<dyn std::error::Error>> {
    let mut opts = Options::new();
    opts.optopt("t", "", "SQLite database (or VIEW_DATABASE)", "DB");
    opts.optopt("n", "", "Maximum commits to print", "N");
    opts.optopt(
        "r",
        "",
        "Start at a full ref name or hash prefix (default branch if omitted)",
        "REV",
    );
    opts.optopt("a", "", "Continue after this commit (exclusive)", "AFTER");
    opts.optflag(
        "N",
        "",
        "Match both kinds for a path without a trailing slash",
    );
    opts.optflag("T", "", "Print one TSV timing line to stderr");
    opts.optopt(
        "R",
        "",
        "Run the query RUNS times on one connection",
        "RUNS",
    );
    opts.optflag("h", "help", "Show this help");
    let matches = opts.parse(raw).map_err(|err| format!("{err}\n{USAGE}"))?;
    if matches.opt_present("h") {
        print!("{}", opts.usage(USAGE));
        return Ok(None);
    }
    let limit = match matches.opt_str("n") {
        Some(n) => n
            .parse()
            .map_err(|err| format!("invalid limit '{n}': {err}"))?,
        None => 1,
    };
    let database = matches.opt_str("t").map(PathBuf::from);
    let rev = matches.opt_str("r");
    let after = matches.opt_str("a");
    let timing = matches.opt_present("T");
    let runs = match matches.opt_str("R") {
        Some(n) => match n.parse() {
            Ok(n) if n > 0 => n,
            _ => return Err(format!("invalid runs '{n}': expected a positive integer").into()),
        },
        None => 1,
    };
    let by_name = matches.opt_present("N");
    let mut free = matches.free.into_iter();
    let repo = free
        .next()
        .ok_or_else(|| format!("repository name required\n{USAGE}"))?;
    let path = free.next();
    if by_name && path.is_none() {
        return Err(format!("-N requires a path\n{USAGE}").into());
    }
    if free.next().is_some() {
        return Err(format!("unexpected argument\n{USAGE}").into());
    }
    Ok(Some(Args {
        database,
        limit,
        rev,
        after,
        by_name,
        timing,
        runs,
        repo,
        path,
    }))
}

/// One query as a caller would issue it: resolve the repository and revision,
/// then read the history, all in one database snapshot. Returns the revision
/// that was used (the full ref name for the default branch).
fn query(conn: &mut Connection, args: &Args) -> Result<(String, HistoryPage), QueryError> {
    let tx = conn.transaction()?;
    let repo = get_repository(&tx, &args.repo)?.ok_or(QueryError::RepoNotFound)?;
    let (rev, hash) = match args.rev.as_deref() {
        Some(rev) => (rev.to_owned(), resolve_rev(&tx, repo.id, Rev::parse(rev))?),
        None => {
            let head = head_ref(&tx, &repo, None)?.ok_or(QueryError::RevNotFound)?;
            (head.full_name, head.commit_hash)
        }
    };
    let after = args.after.as_deref();
    let page = match args.path.as_deref() {
        None => root_log(&tx, repo.id, &hash, after, args.limit)?,
        Some(path) => {
            let target = if let Some(dir) = path.strip_suffix('/') {
                LogPath::Tree(dir)
            } else if args.by_name {
                LogPath::ByName(path)
            } else {
                LogPath::Blob(path)
            };
            path_log(&tx, repo.id, &hash, target, after, args.limit)?
        }
    };
    tx.commit()?;
    Ok((rev, page))
}

fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let database = args
        .database
        .clone()
        .or_else(|| std::env::var_os("VIEW_DATABASE").map(PathBuf::from))
        .ok_or("database path required: use -t or VIEW_DATABASE")?;
    let mut conn = open_read_only(database)?;

    // Timed in-process around the query only: process start-up and opening the
    // database are not part of it.
    let mut times = Vec::with_capacity(args.runs);
    let mut result = None;
    for _ in 0..args.runs {
        let start = Instant::now();
        let current = query(&mut conn, &args)?;
        times.push(start.elapsed().as_secs_f64() * 1000.0);
        result.get_or_insert(current);
    }
    let (rev, page) = result.expect("runs > 0");

    if args.timing {
        let first = times[0];
        times.sort_by(f64::total_cmp);
        eprintln!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{:.3}\t{:.3}\t{:.3}\t{:.3}",
            args.repo,
            rev,
            args.path.as_deref().unwrap_or(""),
            args.limit,
            page.hashes.len(),
            args.runs,
            first,
            times[0],
            times[times.len() / 2],
            times[times.len() - 1],
        );
    }

    let mut out = io::BufWriter::new(io::stdout().lock());
    for hash in page.hashes {
        writeln!(out, "{hash}")?;
    }
    out.flush()?;
    Ok(())
}

fn main() -> std::process::ExitCode {
    let result = parse_args(std::env::args_os().skip(1)).and_then(|args| match args {
        Some(args) => run(args),
        None => Ok(()),
    });
    let Err(err) = result else {
        return std::process::ExitCode::SUCCESS;
    };
    // Broken pipe just means the reader (`| head`) went away.
    if err
        .downcast_ref::<io::Error>()
        .is_some_and(|e| e.kind() == io::ErrorKind::BrokenPipe)
    {
        return std::process::ExitCode::SUCCESS;
    }
    eprintln!("error: {err}");
    std::process::ExitCode::FAILURE
}
