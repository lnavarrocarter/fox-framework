//! Compile memory for HTML bodies, measured with a counting allocator. It is
//! its own test binary so no other test allocates while it measures.

use fox_framework::template::{EngineBuilder, Field, Limits, Record, Type};
use std::{
    alloc::{GlobalAlloc, Layout, System},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

/// The system allocator, tracking live and peak bytes.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call is forwarded unchanged to `System`; only counters are
// added. Test-only: the library itself forbids unsafe code.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let live = LIVE.fetch_add(layout.size(), Ordering::Relaxed) + layout.size();
        PEAK.fetch_max(live, Ordering::Relaxed);
        // SAFETY: same layout contract as the caller's.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: `ptr` came from `System.alloc` with this layout.
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// A body that is almost all line breaks, close to `source_bytes`, needs
/// memory proportional to the source and nothing per line: line spans are
/// computed only when a failure is reported. The sharper span of a rejected
/// tag on the last line still points at that line.
#[test]
fn newline_heavy_bodies_allocate_nothing_per_line() {
    let engine = Arc::new(
        EngineBuilder::new("Page")
            .record(
                "Page",
                Record::new([("title", Field::required(Type::String))]).unwrap(),
            )
            .unwrap()
            // Enough work for a full-size body; memory is what is measured.
            .limits(Limits {
                work: 100_000_000,
                ..Limits::default()
            })
            .build()
            .unwrap(),
    );
    let limit = Limits::default().source_bytes;
    let lines = limit - 64;
    let accepted = format!("Fragment::flow;<p>x</p>{}", "\n".repeat(lines));
    assert!(accepted.len() <= limit);
    // Warm up once so lazily initialized statics do not count.
    engine.compile("Fragment::flow;<p>x</p>").unwrap();
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    engine.compile(&accepted).unwrap();
    let peak = PEAK.load(Ordering::Relaxed) - before;
    // Parsing needs a few copies of the source; per-line spans and line
    // offsets would add 32 bytes per line, about 32 times the source.
    assert!(
        peak < 8 * accepted.len(),
        "compiling {} bytes peaked at {peak} bytes",
        accepted.len()
    );

    let rejected = format!(
        "Fragment::flow;<p>x</p>{}<iframe></iframe>",
        "\n".repeat(lines - 32)
    );
    let error = engine.compile(&rejected).err().unwrap();
    assert_eq!(error.code, "unsupported_html_element");
    let span = error.span.unwrap();
    assert_eq!(&rejected[span.start..span.end], "<iframe></iframe>");
}
