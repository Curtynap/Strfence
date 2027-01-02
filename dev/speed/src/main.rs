//! Speed cases for the library and its C functions.
//!
//! `speed list` prints the name of every case, `speed run CASE COUNT` calls one case COUNT
//! times, and `speed time` prints how long one call of every case takes. `dev/speed.py`
//! counts instructions instead, which other work on the machine hardly changes.

use std::hint::black_box;
use std::time::{Duration, Instant};

#[rustfmt::skip]
mod cases;
#[cfg(feature = "reuse")]
mod reuse;

/// A name, and words to repeat. A case uses the first 30 bytes of them, or 4 KB.
type Text = (&'static str, &'static str);

/// Gets a text, and a buffer half as long. The length of the buffer is the limit.
type Call = fn(&str, &mut [u8]) -> usize;

/// Functions that return the same number and write the same bytes for each of the texts.
type Group = (&'static [Text], &'static [(&'static str, Call)]);

/// One function with one text.
struct Case {
    name: String,
    words: &'static str,
    repeats: usize,
    call: Call,
    /// The next function of the group, which has to give the same result.
    other: Call,
}

/// Aligns the stack of the function that holds it. Otherwise chance does, and copies between
/// local variables take more instructions in some places than in others.
#[repr(align(128))]
struct Aligned<T>(T);

impl Case {
    /// Checks the result once, then makes `count` calls and returns how long they took.
    fn run(&self, count: u32) -> Duration {
        let text = self.words.repeat(self.repeats);
        let mut out = vec![0; text.len() / 2];
        let mut expected = out.clone();
        let number = (self.call)(&text, &mut out);
        assert_eq!(number, (self.other)(&text, &mut expected), "{}", self.name);
        let used = number.min(out.len());
        assert_eq!(out[..used], expected[..used], "{}", self.name);
        let start = black_box(Aligned(Instant::now()));
        for _ in 0..count {
            black_box((self.call)(black_box(&text), black_box(&mut out)));
        }
        start.0.elapsed()
    }

    /// The fastest of many batches, each long enough for a coarse clock.
    fn nanoseconds(&self) -> f64 {
        let mut count = 1;
        while self.run(count) < Duration::from_micros(100) {
            count *= 2;
        }
        let fastest = (0..10).map(|_| self.run(count)).min().unwrap();
        fastest.as_secs_f64() * 1e9 / f64::from(count)
    }
}

fn all_cases() -> Vec<Case> {
    let mut cases = Vec::new();
    for (texts, functions) in cases::GROUPS {
        for (kind, words) in *texts {
            let sizes = [
                ("30", cut(words, 30), 1),
                ("4K", *words, 4096 / words.len()),
            ];
            for (index, (name, call)) in functions.iter().enumerate() {
                for (size, words, repeats) in sizes {
                    cases.push(Case {
                        name: format!("{name}/{kind}-{size}"),
                        words,
                        repeats,
                        call: *call,
                        other: functions[(index + 1) % functions.len()].1,
                    });
                }
            }
        }
    }
    cases
}

/// Cuts at a byte limit with the standard library.
fn cut(text: &str, limit: usize) -> &str {
    let mut end = limit.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let arguments: Vec<&str> = arguments.iter().map(String::as_str).collect();
    let cases = all_cases();
    match arguments[..] {
        ["list"] => cases.iter().for_each(|case| println!("{}", case.name)),
        ["run", name, count] => {
            let case = cases.iter().find(|case| case.name == name);
            case.expect("no such case").run(count.parse().unwrap());
        }
        ["time"] => {
            // A slow moment of the machine can outlast the batches of a case, but not ten rounds.
            let mut times = vec![f64::MAX; cases.len()];
            for _ in 0..10 {
                for (time, case) in times.iter_mut().zip(&cases) {
                    *time = time.min(case.nanoseconds());
                }
            }
            println!("| Case | ns per call |\n| --- | ---: |");
            for (time, case) in times.iter().zip(&cases) {
                println!("| `{}` | {time:.1} |", case.name);
            }
        }
        _ => {
            eprintln!("usage: speed list | run CASE COUNT | time");
            std::process::exit(2);
        }
    }
}
