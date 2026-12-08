//! D8: the performance numbers in the SRS, measured rather than assumed.
//!
//! Ignored by default — it builds ten thousand files and only means anything
//! in a release build. Run it with:
//!
//! ```text
//! cargo test --release --test perf -- --ignored --nocapture
//! ```
//!
//! The numbers it prints are what `docs/PERFORMANCE.md` records. Nothing here
//! asserts a threshold: a threshold that is guessed at and then tuned down to
//! match the code is not a measurement.

use std::io::Write;
use std::time::{Duration, Instant};

use batnotes::config::{Config, Root};
use batnotes::search::{Doc, Indexed};
use batnotes::storage::Storage;

const N: usize = 10_000;

/// Ten thousand notes with realistic-ish bodies, half of them Hebrew so the
/// search is measured on the text this app exists for.
fn fixture(root: &std::path::Path) -> Storage {
    std::fs::create_dir_all(root).unwrap();
    for i in 0..N {
        let body = if i % 2 == 0 {
            format!(
                "note {i} about shabbat and the shopping list\n\
                 lorem ipsum dolor sit amet, consectetur adipiscing elit\n\
                 a third line so previews have something to take\n"
            )
        } else {
            format!(
                "רשימה {i} לשבת\nחלה, יין, נרות\nעוד שורה כדי שלתצוגה המקדימה יהיה מה להראות\n"
            )
        };
        let name = if i % 2 == 0 {
            format!("note-{i}.txt")
        } else {
            format!("רשימה-{i}.txt")
        };
        std::fs::write(root.join(name), body).unwrap();
    }
    let mut cfg = Config::default();
    cfg.roots = vec![Root::new(root.to_path_buf())];
    cfg.fsync = false;
    Storage::new(&cfg)
}

/// Resident set size in bytes, from the kernel. Linux only; elsewhere the
/// measurement is simply not reported.
fn rss_bytes() -> Option<u64> {
    let text = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = text.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4096)
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Building the index is what opening the overlay costs: list the folders,
/// read every note, lowercase it once.
#[test]
#[ignore]
fn measure_ten_thousand_notes() {
    let dir = tempfile::tempdir().unwrap();
    let storage = fixture(&dir.path().join("notes"));

    let before = rss_bytes();

    let t = Instant::now();
    let notes = storage.list_notes().unwrap();
    let ordered = storage.ordered(notes).unwrap();
    let docs: Vec<Doc> = ordered
        .iter()
        .filter_map(|n| n.read().ok().map(|c| Doc::new(n.id(), n.path.clone(), c, n.direction)))
        .collect();
    let index = Indexed::build(docs);
    let opened = t.elapsed();

    let after = rss_bytes();

    println!("\n--- batnotes, {N} notes ---");
    println!("notes indexed          {}", index.len());
    // This is startup, and the explicit "rebuild index" button. Showing the
    // overlay does none of it: the window is presented and the rows are already
    // here.
    println!("index build            {:.1} ms (startup / explicit refresh)", ms(opened));
    if let (Some(b), Some(a)) = (before, after) {
        println!("resident after open    {:.1} MB", a as f64 / 1_048_576.0);
        println!("added by the notes     {:.1} MB", (a.saturating_sub(b)) as f64 / 1_048_576.0);
    }

    // One content hit, one name hit, one Hebrew hit.
    for query in ["shabbat", "note-9998", "רשימה"] {
        let mut times: Vec<Duration> = (0..5).map(|_| Instant::now() - Instant::now()).collect();
        let mut hits = 0;
        for slot in times.iter_mut() {
            let t = Instant::now();
            hits = index.search(query).len();
            *slot = t.elapsed();
        }
        times.sort();
        println!(
            "search {query:>10?}      {:.1} ms (median), {:.1} ms worst, {hits} hits",
            ms(times[2]),
            ms(times[4])
        );
    }

    // What one keystroke costs the UI thread: hand the query to the worker and
    // let it scan. This is the number that has to stay under 16 ms.
    let mut typing: Vec<Duration> = Vec::new();
    for q in ["s", "sh", "sha", "shab", "shabb", "shabba", "shabbat"] {
        let t = Instant::now();
        let _ = index.search(q);
        typing.push(t.elapsed());
    }
    println!(
        "keystroke scan         {:.1} ms median, {:.1} ms worst",
        ms({
            let mut v = typing.clone();
            v.sort();
            v[v.len() / 2]
        }),
        ms(typing.iter().copied().max().unwrap())
    );

    let mut out = std::io::stdout();
    let _ = writeln!(out, "--- end ---");
}
