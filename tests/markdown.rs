use strfence::markdown::{
    MarkdownPiece, clamp_str_markdown, clamp_str_markdown_for_suffix, clamp_utf8_markdown,
    clamp_utf8_markdown_for_suffix,
};

/// Independent model of the supported fence rules: the fence open after `text`.
fn open_fence(text: &str) -> Option<(char, usize)> {
    let mut open: Option<(char, usize)> = None;
    for line in text.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        let rest = line.trim_start_matches(' ');
        let Some(marker) = rest.chars().next().filter(|c| "`~".contains(*c)) else {
            continue;
        };
        let info = rest.trim_start_matches(marker);
        let run = rest.len() - info.len();
        if line.len() - rest.len() > 3 || run < 3 {
            continue;
        }
        open = match open {
            Some((m, n))
                if m == marker && run >= n && info.trim_matches([' ', '\t']).is_empty() =>
            {
                None
            }
            Some(fence) => Some(fence),
            None if marker == '`' && info.contains('`') => None,
            None => Some((marker, run)),
        };
    }
    open
}

fn check(input: &str, cap: usize) {
    let piece = clamp_str_markdown(input, cap);
    let rendered = piece.to_string();
    let context = || format!("input {input:?}, cap {cap}, rendered {rendered:?}");

    assert!(input.starts_with(piece.body()), "{}", context());
    assert!(rendered.starts_with(piece.body()), "{}", context());
    assert_eq!(rendered.len(), piece.rendered_len(), "{}", context());
    assert!(rendered.len() <= cap, "{}", context());
    assert_eq!(piece.original_len(), input.len());
    assert_eq!(piece.dropped_bytes(), input.len() - piece.body().len());
    assert_eq!(piece.was_truncated(), input.len() > cap, "{}", context());

    let mut buffer = vec![0xAA; piece.rendered_len() + 2];
    assert_eq!(piece.write_into(&mut buffer), Some(rendered.len()));
    assert_eq!(&buffer[..rendered.len()], rendered.as_bytes());
    assert_eq!(&buffer[rendered.len()..], [0xAA; 2]);

    if piece.was_truncated() {
        assert_eq!(open_fence(&rendered), None, "{}", context());
        assert_eq!(
            piece.closes_fence(),
            open_fence(piece.body()).is_some(),
            "{}",
            context()
        );
        assert!(!piece.body().ends_with(['\n', '\r']), "{}", context());
        // The cut never changes what the source meant: whole lines before it agree.
        let line_start = piece.body().rfind(['\n', '\r']).map_or(0, |at| at + 1);
        let line_end = input[piece.body().len()..]
            .find(['\n', '\r'])
            .map_or(input.len(), |at| piece.body().len() + at);
        if line_end > piece.body().len() {
            assert_eq!(
                open_fence(piece.body()),
                open_fence(&input[..line_start]),
                "{}",
                context()
            );
        }
    } else {
        assert_eq!(rendered, input);
    }
    assert_eq!(clamp_utf8_markdown(input.as_bytes(), cap), Ok(piece));
}

#[test]
fn every_small_document_holds_the_invariants_at_every_cap() {
    const TOKENS: [&str; 11] = [
        "```", "~~~", "`", "a", " ", "\n", "\r\n", "\r", "# ", "é", "    ",
    ];
    let mut documents = vec![String::new()];
    let mut level = documents.clone();
    for _ in 0..5 {
        level = level
            .iter()
            .flat_map(|head| TOKENS.iter().map(move |token| format!("{head}{token}")))
            .collect();
        documents.extend_from_slice(&level);
    }
    for document in &documents {
        for cap in 0..=document.len() {
            check(document, cap);
        }
    }
}

#[test]
fn longer_documents_hold_the_invariants_and_suffix_contract_at_every_cap() {
    for document in [
        "# Title\n\nIntro paragraph.\n\n```rust\nlet a = 1;\n\nlet b = 2;\n```\n\nAfter.\n",
        "````md\n```\ninner\n```\n````\ntail text",
        "~~~\n```\nnot a close\n~~~~  \r\nafter\r\n\r\n## Next\r\nmore",
        "   ```\n  code é🦀\n   ```\n    ```\n    indented\n",
        "```unclosed\nbody one\nbody two\nbody three",
        "one very long first line without any break until here\nshort",
    ] {
        for cap in 0..=document.len() + 1 {
            check(document, cap);
            for suffix in [0, 1, 4, 200, usize::MAX] {
                let piece = clamp_str_markdown_for_suffix(document, cap, suffix);
                let expected = if document.len() <= cap {
                    clamp_str_markdown(document, cap)
                } else {
                    clamp_str_markdown(document, cap.saturating_sub(suffix))
                };
                assert_eq!(piece, expected);
                assert_eq!(
                    clamp_utf8_markdown_for_suffix(document.as_bytes(), cap, suffix),
                    Ok(piece)
                );
            }
        }
        check(document, usize::MAX);
    }
}

fn rendered(input: &str, cap: usize) -> String {
    clamp_str_markdown(input, cap).to_string()
}

#[test]
fn breaks_prefer_blocks_then_lines_then_words_then_scalars() {
    let text = "First part.\n\nSecond line one\nline two";
    assert_eq!(rendered(text, 20), "First part.");
    // The only block boundary fills less than half the budget, so a line wins.
    assert_eq!(rendered(text, 30), "First part.\n\nSecond line one");
    assert_eq!(rendered("intro\n# Heading\nbody body", 11), "intro");
    // A heading is not left stranded at the end unless nothing else fits.
    assert_eq!(
        rendered("Intro.\n\n## Details\nMore text here.", 20),
        "Intro."
    );
    assert_eq!(rendered("# Title\nMore text here.", 12), "# Title");
    assert_eq!(rendered("alpha beta gamma", 12), "alpha beta");
    assert_eq!(rendered("alpha beta gamma", 10), "alpha beta");
    assert_eq!(rendered("ééé", 5), "éé");
}

#[test]
fn code_blocks_are_closed_with_their_own_fence() {
    assert_eq!(rendered("`````\nabc\ndef\n`````", 16), "`````\nabc\n`````");
    assert_eq!(
        rendered("```\nalpha beta gamma\n```", 18),
        "```\nalpha beta\n```"
    );
    // No room for content inside the block, so keep only what precedes it.
    assert_eq!(rendered("hi\n```\ncode\n```", 10), "hi");
    assert_eq!(rendered("```\ncode\n```", 8), "");
    assert_eq!(rendered("```\na\n```\nlonger text", 12), "```\na\n```");
}

#[test]
fn a_cut_line_never_turns_into_a_fence() {
    // The whole line is inline code; "```a" alone would open a block.
    assert_eq!(rendered("```a`b and more", 4), "");
    assert_eq!(rendered("```a`b```\nnext line", 12), "```a`b```");
    // Inside a block "``` x" is content; "```" alone would close it.
    let piece = clamp_str_markdown("```\n``` x\n```", 11);
    assert_eq!(open_fence(&piece.to_string()), None);
}

#[test]
fn utf8_errors_match_the_standard_library_at_every_cap() {
    for input in [
        &b"```\na\xff"[..],
        b"ok\n\xe2\x82",
        b"\xc3",
        b"a\n\n# b\n\xf0\x9f\xa6",
    ] {
        let expected = std::str::from_utf8(input).unwrap_err();
        for cap in 0..=input.len() + 5 {
            assert_eq!(clamp_utf8_markdown(input, cap), Err(expected));
            assert_eq!(clamp_utf8_markdown_for_suffix(input, cap, 3), Err(expected));
        }
    }
}

#[test]
fn short_destinations_are_untouched_and_debug_hides_text() {
    let piece: MarkdownPiece<'_> = clamp_str_markdown("```\nsecret\nmore\n```", 15);
    assert_eq!(piece.to_string(), "```\nsecret\n```");
    let mut short = [7; 13];
    assert_eq!(piece.write_into(&mut short), None);
    assert_eq!(short, [7; 13]);
    assert!(!format!("{piece:?}").contains("secret"));
}
