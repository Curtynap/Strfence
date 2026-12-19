//! Measure truncation, lossless iteration and live delivery independently.
//! Run with `cargo run --release --offline --example chunk_bench`.

#[path = "support/alloc.rs"]
mod alloc;

use alloc::observe_allocs;
use std::hint::black_box;
use std::time::{Duration, Instant};
use strfence::{ChunkError, chunk_str, chunk_utf8, stream::StreamChunker, truncate_str};

const SAMPLES: usize = 31;
const MAX_CAP: usize = 4096;

fn measure<T>(name: &str, bytes_scanned: Option<u32>, mut operation: impl FnMut() -> T) {
    let mut samples = [0.0; SAMPLES];
    for ns in &mut samples {
        let ((elapsed, count), calls, bytes) = observe_allocs(|| {
            let start = Instant::now();
            let mut count = 0_u32;
            loop {
                for _ in 0..16 {
                    black_box(operation());
                }
                count += 16;
                let elapsed = start.elapsed();
                if elapsed >= Duration::from_millis(3) {
                    break (elapsed, count);
                }
            }
        });
        assert_eq!((calls, bytes), (0, 0), "{name} allocated");
        *ns = elapsed.as_secs_f64() * 1e9 / f64::from(count);
    }
    samples.sort_unstable_by(f64::total_cmp);
    let median = samples[SAMPLES / 2];
    let p95 = samples[(SAMPLES * 95).div_ceil(100) - 1];
    let speed = bytes_scanned.map_or_else(
        || "-".to_owned(),
        |n| format!("{:.1}", f64::from(n) * 1e9 / median / 1_048_576.0),
    );
    println!(
        "{name:<20} {median:>11.1} {p95:>11.1} {speed:>11} {allocs:>8}",
        allocs = 0
    );
}

fn run(input: &str, cap: usize) {
    let mut buf = [0_u8; MAX_CAP];
    let bytes = u32::try_from(input.len()).unwrap();
    let mut expected = chunk_str(input, cap).unwrap();
    let first = expected.clone().next().unwrap();
    assert_eq!(truncate_str(input, cap).text(), first);
    // A partially filled chunk needs the next scalar to establish the boundary.
    let trigger = if first.len() == cap {
        cap
    } else {
        first.len() + input[first.len()..].chars().next().unwrap().len_utf8()
    };
    let head = &input.as_bytes()[..trigger];
    let mut live = StreamChunker::new(&mut buf[..cap]).unwrap();
    let mut delivered = 0;
    live.push(head, |part| {
        assert_eq!(Some(part), expected.next());
        delivered += 1;
    })
    .unwrap();
    assert_eq!(delivered, 1);
    live.push(&input.as_bytes()[trigger..], |part| {
        assert_eq!(Some(part), expected.next());
    })
    .unwrap();
    live.finish(|part| assert_eq!(Some(part), expected.next()))
        .unwrap();
    assert_eq!(expected.next(), None);

    println!("input bytes={bytes}, limit={cap}, bytes to first output={trigger}");
    measure("truncate_str", None, || {
        truncate_str(black_box(input), black_box(cap))
    });
    measure("chunk_str / all", Some(bytes), || {
        for part in chunk_str(black_box(input), black_box(cap)).unwrap() {
            black_box(part);
        }
    });
    measure("stream / first", None, || {
        let mut stream = StreamChunker::new(black_box(&mut buf[..cap])).unwrap();
        stream
            .push(black_box(head), |part| {
                black_box(part);
            })
            .unwrap();
    });
    measure("stream / all", Some(bytes), || {
        let mut stream = StreamChunker::new(black_box(&mut buf[..cap])).unwrap();
        let consume = |part: &str| {
            black_box(part);
        };
        stream.push(black_box(input.as_bytes()), consume).unwrap();
        stream.finish(consume).unwrap();
    });
}

fn main() {
    let (_, calls, _) = observe_allocs(|| vec![black_box(0_u8); black_box(64)]);
    assert!(calls > 0, "allocator probe failed");
    println!(
        "Samples={SAMPLES}, batch duration >=3 ms, throughput uses input bytes per median time"
    );
    println!("operation              median ns      p95 ns       MiB/s   allocs");
    run("café!", 4);
    run(&"a🦀éλ中".repeat(87_381), MAX_CAP);
    let malformed = b"abcdefghij\xff";
    assert!(
        matches!(chunk_utf8(malformed, 4), Err(ChunkError::InvalidUtf8(e)) if e.valid_up_to() == 10)
    );
    measure("invalid UTF-8", None, || {
        chunk_utf8(black_box(malformed), black_box(4)).unwrap_err()
    });
    assert!(matches!(
        chunk_str("Go🦀!", 3),
        Err(ChunkError::CharacterTooWide { offset: 2, .. })
    ));
    measure("oversized scalar", None, || {
        chunk_str(black_box("Go🦀!"), black_box(3)).unwrap_err()
    });
}
