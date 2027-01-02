use strfence::markdown::{
    MarkdownChunk, MarkdownChunkError, chunk_str_markdown, chunk_utf8_markdown,
};

/// Independent model of top-level fences: whether `text` leaves one open.
fn leaves_fence_open(text: &str) -> bool {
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
    open.is_some()
}

/// Checks every promise that holds for any input, and returns the chunks.
fn checked(input: &str, limit: usize) -> Option<Vec<String>> {
    let chunks = chunk_str_markdown(input, limit);
    assert_eq!(
        chunks
            .as_ref()
            .map(|c| c.clone().collect::<Vec<_>>())
            .map_err(|e| *e),
        chunk_utf8_markdown(input.as_bytes(), limit).map(Iterator::collect::<Vec<_>>),
    );
    let chunks: Vec<MarkdownChunk<'_>> = chunks.ok()?.collect();
    let mut offset = 0;
    let mut output = Vec::new();
    for chunk in &chunks {
        let rendered = chunk.to_string();
        assert!(!chunk.body().is_empty(), "{input:?}, limit {limit}");
        assert_eq!(chunk.offset(), offset, "{input:?}, limit {limit}");
        offset += chunk.body().len();
        assert!(
            rendered.len() <= limit,
            "{input:?}, limit {limit}, {rendered:?}"
        );
        assert_eq!(rendered.len(), chunk.rendered_len());
        assert!(rendered.contains(chunk.body()));
        assert_eq!(
            rendered == chunk.body(),
            !chunk.closes_fence() && chunk.rendered_len() == chunk.body().len()
        );
        let mut buffer = vec![0xAA; rendered.len() + 1];
        assert_eq!(chunk.write_into(&mut buffer), Some(rendered.len()));
        assert_eq!(&buffer[..rendered.len()], rendered.as_bytes());
        assert_eq!(buffer[rendered.len()], 0xAA);
        output.push(rendered);
    }
    let joined: String = chunks.iter().map(MarkdownChunk::body).collect();
    assert_eq!(joined, input, "limit {limit}");
    if input.len() <= limit {
        assert!(output.len() <= 1 && output.concat() == input);
    }
    Some(output)
}

#[test]
fn every_small_document_rejoins_within_every_limit() {
    const TOKENS: [&str; 11] = [
        "```", "~~~", "`", "a", " ", "\n", "\r\n", "- ", "> ", "é", "😀",
    ];
    let mut documents = vec![String::new()];
    let mut level = documents.clone();
    for _ in 0..4 {
        level = level
            .iter()
            .flat_map(|head| TOKENS.iter().map(move |token| format!("{head}{token}")))
            .collect();
        documents.extend_from_slice(&level);
    }
    for document in &documents {
        // Extra lines make room to split blocks that the tokens open.
        for text in [document.clone(), format!("{document}\nb c\n\nd\n```\ne")] {
            for limit in 1..=text.len() {
                let Some(chunks) = checked(&text, limit) else {
                    continue;
                };
                if chunks.len() > 1 && !text.contains(['-', '>']) {
                    for chunk in chunks {
                        assert!(!leaves_fence_open(&chunk), "{text:?}, {limit}, {chunk:?}");
                    }
                }
            }
        }
    }
}

fn split(input: &str, limit: usize) -> Vec<String> {
    checked(input, limit).unwrap()
}

#[test]
fn split_code_blocks_close_and_reopen() {
    for (input, limit, expected) in [
        (
            "```sh\none\ntwo\nthree\n```\n",
            21,
            &["```sh\none\ntwo\n```", "```sh\nthree\n```\n"][..],
        ),
        // A long info string is dropped before the limit is rejected.
        (
            "```language-name\none\ntwo\nthree\n```",
            30,
            &["```language-name\none\ntwo\n```", "```\nthree\n```"],
        ),
        // An unclosed source fence is closed once the document is split.
        (
            "~~~\none\ntwo\nthree",
            15,
            &["~~~\none\ntwo\n~~~", "~~~\nthree\n~~~"],
        ),
        // Indentation and longer runs are kept.
        (
            "  ````\n  a```\n  b\n  c\n  ````",
            22,
            &["  ````\n  a```\n  ````", "  ````\n  b\n  c\n  ````"],
        ),
        (
            "> ```\n> one\n> two\n> ```\n",
            19,
            &["> ```\n> one\n> ```", "> ```\n> two\n> ```\n"],
        ),
        // A list marker comes back with the number and width it had.
        (
            "3.  ```\n    one\n    two\n    ```\n",
            24,
            &["3.  ```\n    one\n    ```", "3.  ```\n    two\n    ```\n"],
        ),
        (
            "007) a\n\n     ```\n     one\n     two\n     ```\n",
            36,
            &[
                "007) a\n\n     ```\n     one\n     ```",
                "007) ```\n     two\n     ```\n",
            ],
        ),
        // A long code line stays in its block and container.
        (
            "- ```\n  one two three four\n  ```",
            26,
            &["- ```\n  one two \n  ```", "- ```\n  three four\n  ```"],
        ),
    ] {
        assert_eq!(split(input, limit), expected, "{input:?}, limit {limit}");
    }
}

#[test]
fn breaks_keep_blocks_and_headings_together() {
    for (input, limit, expected) in [
        (
            "One.\n\nTwo.\n\nThree.",
            14,
            &["One.\n\nTwo.\n\n", "Three."][..],
        ),
        (
            "One two.\n\n## Head\n\nText here.",
            20,
            &["One two.\n\n", "## Head\n\nText here."],
        ),
        (
            "One two.\n\nHead\n----\n\nText here.",
            23,
            &["One two.\n\n", "Head\n----\n\nText here."],
        ),
        (
            "Text.\n```\ncode\n```\nMore text.",
            20,
            &["Text.\n```\ncode\n```\n", "More text."],
        ),
        ("alpha beta gamma", 12, &["alpha beta ", "gamma"]),
        ("日本語の文章", 10, &["日本語", "の文章"]),
        ("one\r\ntwo\r\nthree", 10, &["one\r\ntwo\r\n", "three"]),
        // A cut avoids starting the next chunk with something that looks like a block.
        ("alpha beta - gamma", 11, &["alpha ", "beta - ", "gamma"]),
        (
            "a b <!-- hidden --> after",
            18,
            &["a ", "b <!-- hidden --> ", "after"],
        ),
    ] {
        assert_eq!(split(input, limit), expected, "{input:?}, limit {limit}");
    }
}

#[test]
fn a_word_that_fits_in_the_next_chunk_is_not_split() {
    for (input, limit, expected) in [
        (
            "Read this:\nhttps://example.com/guide/start\n",
            32,
            &["Read this:\n", "https://example.com/guide/start\n"][..],
        ),
        // One byte too long for a chunk of its own.
        (
            "Read this:\nhttps://example.com/guide/start\n",
            30,
            &["Read this:\nhttps://example.com", "/guide/start\n"],
        ),
        (
            "> Read this:\n> https://example.com/guide/start\n",
            40,
            &["> Read this:\n", "> https://example.com/guide/start\n"],
        ),
        // Text without spaces is still cut to fill a chunk, but next to a link, not in it.
        (
            "说明\n世界的文章和消息世界的文章和消息\n",
            40,
            &["说明\n世界的文章和消息世界的", "文章和消息\n"],
        ),
        (
            "请看：https://example.com/guide/start\n",
            36,
            &["请看：", "https://example.com/guide/start\n"],
        ),
        (
            "Docs\nexample.com/guide世界的文章\n",
            22,
            &["Docs\nexample.com/guide", "世界的文章\n"],
        ),
    ] {
        assert_eq!(split(input, limit), expected, "{input:?}, limit {limit}");
    }
}

#[test]
fn headings_tables_and_last_words_are_not_stranded() {
    for (input, limit, expected) in [
        // A section heading goes with its first subheading.
        (
            "- A fix for zero capacity\n\n## 0.3.0\n\n### Changed\n\n- One\n- Two\n",
            40,
            &[
                "- A fix for zero capacity\n\n",
                "## 0.3.0\n\n### Changed\n\n- One\n- Two\n",
            ][..],
        ),
        (
            "- A fix for zero capacity\n\n0.3.0\n-----\n\n### Changed\n\n- One\n- Two\n",
            44,
            &[
                "- A fix for zero capacity\n\n",
                "0.3.0\n-----\n\n### Changed\n\n- One\n- Two\n",
            ],
        ),
        // Headings alone still break between lines.
        (
            "# A\n## B\n# C\n## D\n",
            14,
            &["# A\n## B\n# C\n", "## D\n"],
        ),
        // A chunk of only blank lines would show nothing.
        (
            "Run the tests first.\n",
            20,
            &["Run the tests ", "first.\n"],
        ),
        (
            "one two\n\nthree four\n\n",
            19,
            &["one two\n\nthree ", "four\n\n"],
        ),
        ("hello\n", 5, &["hello", "\n"]),
        // A table's header stays with the row below it, and its rows stay whole.
        (
            "Set these options:\n\n| Option | Default |\n|--------|---------|\n| `retries` | `3` |\n",
            45,
            &[
                "Set these options:\n\n",
                "| Option | Default |\n|--------|---------|\n",
                "| `retries` | `3` |\n",
            ],
        ),
        (
            "> a b c d e f\n> | a | b |\n> | - | - |\n> | c | d |\n",
            30,
            &[
                "> a b c d e f\n",
                "> | a | b |\n> | - | - |\n",
                "> | c | d |\n",
            ],
        ),
    ] {
        assert_eq!(split(input, limit), expected, "{input:?}, limit {limit}");
    }
}

#[test]
fn chunks_that_start_inside_containers_keep_their_meaning() {
    for (input, limit, expected) in [
        (
            "> one two three four",
            14,
            &["> one two ", "> three four"][..],
        ),
        // Without the marker line, the fence would show as indented code.
        (
            "- a\n  - bcdefghij\n\n    ```\n    x\n    ```\n",
            34,
            &["- a\n  - bcdefghij\n\n", "- -\n    ```\n    x\n    ```\n"],
        ),
        // Markers too far apart to share a line get a line each.
        (
            "-   a\n\n       -   ```\n           one one\n           two two\n           ```\n",
            60,
            &[
                "-   a\n\n       -   ```\n           one one\n           ```",
                "  -\n      -    ```\n           two two\n           ```\n",
            ],
        ),
        // Three bare bullets would be a thematic break.
        (
            "- - - abcdefghijk\n\n      ```\n      x\n      ```\n",
            36,
            &[
                "- - - abcdefghijk\n\n",
                "- - +\n      ```\n      x\n      ```\n",
            ],
        ),
    ] {
        assert_eq!(split(input, limit), expected, "{input:?}, limit {limit}");
    }
}

#[test]
fn text_stays_text_when_a_chunk_starts_inside_it() {
    for (input, limit, expected) in [
        // Without the marker, the nested items would show as code.
        (
            "- A `Display` impl is generated.\n\n  The messages support this:\n\n    - one\n    - two\n",
            60,
            &[
                "- A `Display` impl is generated.\n\n  ",
                "- The messages support this:\n\n    - one\n    - two\n",
            ][..],
        ),
        (
            "* To skip a macro, name it.\n\n  Example:\n\n    ```rust\n    x\n    ```\n",
            48,
            &[
                "* To skip a macro, name it.\n\n  Example:\n\n",
                "*\n    ```rust\n    x\n    ```\n",
            ],
        ),
        // Only a list item can be followed by `2.`, which would continue other text.
        (
            "1. Read the whole file and then sort it\n2. Close it\n3. Stop\n",
            36,
            &[
                "1. Read the whole file and then ",
                "1. sort it\n2. Close it\n3. Stop\n",
            ],
        ),
        // Without the marker, the rule would turn the cut text into a heading.
        (
            "- One bullet that is cut in the middle\n---\n\nNext section.\n",
            36,
            &[
                "- One bullet that is cut in the ",
                "- middle\n---\n\nNext section.\n",
            ],
        ),
        // The rest of an item stays above the next one.
        (
            "- One item that has to be split here\n- Two\n\n      - Three\n",
            32,
            &[
                "- One item that has to be split ",
                "- here\n- Two\n\n      - Three\n",
            ],
        ),
        // The earlier chunk keeps indentation that would make the next one code.
        (
            "- `ENDJMP`: Use one jump.\n            This is bad for speed,\n            but small.\n",
            50,
            &[
                "- `ENDJMP`: Use one jump.\n            ",
                "- This is bad for speed,\n            but small.\n",
            ],
        ),
        (
            "> one two three\n>       four five six\n> seven\n",
            30,
            &["> one two three\n>       ", "> four five six\n> seven\n"],
        ),
        (
            "<p align=\"center\">\n    <a href=\"https://a.example\">One</a>\n    <a href=\"https://b.example\">Two</a>\n</p>\n",
            70,
            &[
                "<p align=\"center\">\n    <a href=\"https://a.example\">One</a>\n    ",
                "<a href=\"https://b.example\">Two</a>\n</p>\n",
            ],
        ),
        // But not if a heading would be left. Then the chunk ends elsewhere.
        (
            "Install it first\n    with pip\n    # from a file\n",
            46,
            &["Install it first\n    with pip\n    # from a ", "file\n"],
        ),
        // The next item has already ended this block.
        (
            "- ```\n  code one two three\n- next item here\n",
            36,
            &["- ```\n  code one two three\n  ```", "- next item here\n"],
        ),
    ] {
        assert_eq!(split(input, limit), expected, "{input:?}, limit {limit}");
    }
}

#[test]
fn list_items_keep_their_level() {
    for (input, limit, expected) in [
        // The earlier chunk keeps the indentation, so that the markers can share a line.
        (
            "- first item\n  - second item\n  - third item\n- fourth\n",
            32,
            &[
                "- first item\n  - second item\n  ",
                "- - third item\n- fourth\n",
            ][..],
        ),
        (
            "- a\n  - one two three four five\n  - six\n",
            26,
            &["- a\n  - one two three ", "- - four five\n  - six\n"],
        ),
        // Every marker keeps its width, which the lines below it depend on.
        (
            "1.  Step one\n\n    - a first\n    - b second\n\n2.  Step two\n",
            40,
            &[
                "1.  Step one\n\n    - a first\n    ",
                "1.  - b second\n\n2.  Step two\n",
            ],
        ),
        // There is no room for the indentation, so the marker gets its own line.
        (
            "- one\n\n  two three four\n\n  five\n\n  ---\n\n- six\n",
            24,
            &[
                "- one\n\n  two three four\n",
                "-\n  five\n\n  ---\n\n- six\n",
            ],
        ),
        (
            "> - one two three four\n>   five six\n> - seven\n",
            24,
            &[
                "> - one two three four\n",
                "> -\n>   five six\n",
                "> - seven\n",
            ],
        ),
        // A line can belong to the item without any indentation.
        (
            "- one two three\nfour five six\n- seven\n",
            20,
            &["- one two three\n", "- four five six\n", "- seven\n"],
        ),
        // The tag ends the nested item, although it lies past the limit in its own line.
        (
            "* ree\n  1.    this\n     <details",
            11,
            &["* ree\n  ", "* 1.    thi", "s\n     ", "* <details"],
        ),
    ] {
        assert_eq!(split(input, limit), expected, "{input:?}, limit {limit}");
    }
}

/// Independent model of lists with only `-` markers: every word with how many items it is
/// in. Returns `None` if a line is indented like code, or is only in its item because it
/// continues a paragraph.
fn word_levels(text: &str) -> Option<Vec<(&str, usize)>> {
    let mut items: Vec<usize> = Vec::new();
    let mut paragraph = false;
    let mut words = Vec::new();
    for line in text.lines() {
        let mut rest = line.trim_start();
        let mut column = line.len() - rest.len();
        if rest.is_empty() {
            paragraph = false;
            continue;
        }
        let matched = items.iter().take_while(|&&start| column >= start).count();
        let lazy = matched < items.len() && paragraph && !rest.starts_with('-');
        items.truncate(matched);
        if lazy || column >= items.last().unwrap_or(&0) + 4 {
            return None;
        }
        while let Some(after) = rest.strip_prefix('-') {
            rest = after.trim_start();
            column += 1 + (after.len() - rest.len()).max(1);
            items.push(column);
        }
        paragraph = !rest.is_empty();
        words.extend(rest.split(' ').map(|word| (word, items.len())));
    }
    words.retain(|(word, _)| !word.is_empty());
    Some(words)
}

#[test]
fn every_word_of_a_split_list_keeps_its_level() {
    const LINES: [&str; 7] = [
        "- aa bb cc\n",
        "  - dd ee ff\n",
        "    - gg hh\n",
        "  ii jj kk\n",
        "    ll mm\n",
        "nn oo\n",
        "\n",
    ];
    let mut documents = vec!["- a b c\n  - d e\n".to_string()];
    for _ in 0..4 {
        documents = documents
            .iter()
            .flat_map(|head| LINES.iter().map(move |line| format!("{head}{line}")))
            .collect();
    }
    let mut checked = 0;
    for document in &documents {
        let Some(levels) = word_levels(document) else {
            continue;
        };
        for limit in [24, 28, 33, 44] {
            let chunks = split(document, limit);
            let shown: Option<Vec<_>> = chunks.iter().map(|chunk| word_levels(chunk)).collect();
            assert_eq!(
                shown.map(|chunks| chunks.concat()),
                Some(levels.clone()),
                "{document:?}, limit {limit}: {chunks:?}"
            );
            checked += 1;
        }
    }
    assert!(checked > 3000, "{checked} checks");
}

#[test]
fn split_tables_repeat_their_header() {
    for (input, limit, expected) in [
        (
            "| a | b |\n|---|---|\n| one | two |\n| three | four |\n| five | six |\n",
            50,
            &[
                "| a | b |\n|---|---|\n| one | two |\n",
                "| a | b |\n|---|---|\n| three | four |\n",
                "| a | b |\n|---|---|\n| five | six |\n",
            ][..],
        ),
        // In a list item or quote, both rows get what keeps them in there.
        (
            "- | a | b |\n  |---|---|\n  | one | two |\n  | three | four |\n",
            48,
            &[
                "- | a | b |\n  |---|---|\n  | one | two |\n",
                "- | a | b |\n  |---|---|\n  | three | four |\n",
            ],
        ),
        (
            "> a | b\n> --|:-:\n> one | two\n> three | four\n",
            40,
            &[
                "> a | b\n> --|:-:\n> one | two\n",
                "> a | b\n> --|:-:\n> three | four\n",
            ],
        ),
        // The first two rows would take more than half of each chunk.
        (
            "| a long header | another |\n|---|---|\n| one | two |\n| three | four |\n",
            60,
            &[
                "| a long header | another |\n|---|---|\n| one | two |\n",
                "| three | four |\n",
            ],
        ),
        // Both lines need the same number of cells, and `\|` does not end one.
        (
            "| a | b |\n|---|\n| one | two |\n| three | four |\n",
            34,
            &["| a | b |\n|---|\n| one | two |\n", "| three | four |\n"],
        ),
        (
            "| a \\| b |\n|---|\n| one |\n| two two |\n",
            36,
            &[
                "| a \\| b |\n|---|\n| one |\n",
                "| a \\| b |\n|---|\n| two two |\n",
            ],
        ),
        // A line that starts a list ends the table.
        (
            "| a | b |\n|---|---|\n| one | two |\n101. text\n| three | four |\n",
            36,
            &[
                "| a | b |\n|---|---|\n| one | two |\n",
                "101. text\n| three | four |\n",
            ],
        ),
    ] {
        assert_eq!(split(input, limit), expected, "{input:?}, limit {limit}");
    }
}

/// Independent model of tables with two columns: the lines that show as rows.
fn rows(text: &str) -> Vec<&str> {
    let lines: Vec<_> = text.lines().collect();
    let mut rows = Vec::new();
    let mut in_table = false;
    for (index, line) in lines.iter().enumerate() {
        let is_header = line.matches('|').count() == 3 && lines.get(index + 1) == Some(&"|-|-|");
        in_table = !line.is_empty() && (in_table || is_header);
        if in_table {
            rows.push(*line);
        }
    }
    rows
}

#[test]
fn every_row_of_a_split_table_shows_as_a_row() {
    const LINES: [&str; 6] = [
        "| a | b |\n",
        "|-|-|\n",
        "| cc dd | ee |\n",
        "| ff gg hh | ii jj |\n",
        "kk ll\n",
        "\n",
    ];
    let mut documents = vec!["| c | d |\n|-|-|\n".to_string()];
    for _ in 0..5 {
        documents = documents
            .iter()
            .flat_map(|head| LINES.iter().map(move |line| format!("{head}{line}")))
            .collect();
    }
    for document in &documents {
        for limit in [54, 60, 72] {
            let chunks = split(document, limit);
            let bodies = chunk_str_markdown(document, limit).unwrap();
            let mut shown = Vec::new();
            for (chunk, body) in chunks.iter().zip(bodies.map(|chunk| chunk.body())) {
                // Only the first two rows are ever added here.
                let added = if chunk == body { 0 } else { 2 };
                shown.extend_from_slice(&rows(chunk)[added..]);
            }
            assert_eq!(
                shown,
                rows(document),
                "{document:?}, limit {limit}: {chunks:?}"
            );
        }
    }
}

#[test]
fn a_table_or_code_block_that_fits_in_a_chunk_is_not_split() {
    for block in [
        "| a | b |\n|---|---|\n| one | two |\n| three | four |\n",
        "```sh\nmake\n\nmake test\nmake install\n```\n",
    ] {
        for text in ["Some words.\n\n", "Some words.\n", "One.\n\nTwo.\n\n"] {
            let input = format!("{text}{block}\nThe end of it.\n");
            for limit in block.len()..input.len() {
                let chunks = split(&input, limit);
                assert!(
                    chunks.iter().any(|chunk| chunk.contains(block.trim_end())),
                    "limit {limit}: {chunks:?}"
                );
            }
        }
    }
}

#[test]
fn paragraph_lines_that_would_start_a_block_do_not_start_a_chunk() {
    for (input, expected) in [
        (
            "Words and words\n101. is a number\nhere\n",
            ["Words and words\n101.", " is a number\nhere\n"],
        ),
        (
            "Words and words\n<b>\nhere and here\n",
            ["Words and words\n<b>\n", "here and here\n"],
        ),
        (
            "Words and words\n[a]: is no link\nhere\n",
            ["Words and words\n[a]:", " is no link\nhere\n"],
        ),
    ] {
        assert_eq!(split(input, 20), expected, "{input:?}");
    }
}

#[test]
fn code_in_list_items_stays_exact() {
    // Each layout has `def f():` and an indented `return 1`, split between the two.
    for (open, prefix, reopened) in [
        ("1. Run this:\n\n    ```py\n", "    ", "1.\n    ```py\n"),
        ("- Run this:\n\n    ```py\n", "    ", "-\n    ```py\n"),
        ("1. Run this:\n\n   ```py\n", "   ", "1. ```py\n"),
        (
            "1. a\n   - b\n\n       ```py\n",
            "       ",
            "1. -\n       ```py\n",
        ),
        (
            "> - Run this:\n>\n>     ```py\n",
            ">     ",
            "> -\n>     ```py\n",
        ),
        // Nested with four spaces, so both markers do not fit on one line.
        (
            "-   a\n\n    -   b\n\n        ```py\n",
            "        ",
            "-   -   ```py\n",
        ),
        (
            "-    a\n\n       -    b\n\n            ```py\n",
            "            ",
            "   -\n       -    ```py\n",
        ),
    ] {
        let first = format!("{open}{prefix}def f():  # with a longer comment\n");
        let second = format!("{prefix}    return 1\n{prefix}```\n");
        let limit = first.len() + prefix.len() + 3;
        assert_eq!(
            split(&format!("{first}{second}"), limit),
            [format!("{first}{prefix}```"), format!("{reopened}{second}")],
            "limit {limit}"
        );
    }
    // A first marker indented this far cannot move, so the code gains its fence's two spaces.
    assert_eq!(
        split(
            "   -    a\n\n          ```\n          b\n          c\n          ```\n",
            50
        ),
        [
            "   -    a\n\n          ```\n          b\n          ```",
            "   -    ```\n          c\n          ```\n"
        ]
    );
    // Without room for a line of its own, the marker shares the fence's line.
    assert_eq!(
        split("1. a\n\n    ```\n    bcdefg\n    ```\n", 23)
            .last()
            .unwrap(),
        "1. ```\n    fg\n    ```\n"
    );
}

#[test]
fn code_after_a_split_list_item_stays_fenced() {
    for (input, limit, expected) in [
        // A rule cannot be cut, so its blank line starts the next chunk. The marker is
        // added to that line, since an empty item cannot be followed by a blank one.
        (
            "10. *********************\n\n    ```\n    x\n    ```\n",
            26,
            &[
                "10. *********************\n",
                "10.\n    ```\n    x\n    ```\n",
            ][..],
        ),
        // The same with markers that each need their own line.
        (
            "-    a\n\n       -    *********************************************\n\n            ```\n            x\n            ```\n",
            63,
            &[
                "-    a\n\n",
                "   -\n       -    *********************************************\n",
                "   -\n        -\n            ```\n            x\n            ```\n",
            ],
        ),
        (
            "- - bcdefghijklmnopqrstuvwxyz\n\n    ```\n    x\n    ```\n",
            26,
            &[
                "- - bcdefghijklmnopqrstuvw",
                "- - xyz\n\n",
                "- -\n    ```\n    x\n    ```\n",
            ],
        ),
        (
            "-   a\n\n    -   Run this now:\n\n        ```\n        x\n        ```\n",
            46,
            &[
                "-   a\n\n    -   Run this now:\n\n",
                "  -\n      -\n        ```\n        x\n        ```\n",
            ],
        ),
    ] {
        assert_eq!(split(input, limit), expected, "{input:?}, limit {limit}");
    }
}

#[test]
fn lines_longer_than_a_chunk_can_end_next_to_wide_characters() {
    // The search for the next line once stepped into the middle of a character.
    for input in [
        "🦀é🦀",
        "ééé🦀",
        "🦀- 🦀",
        "```🦀```",
        "🦀  🦀",
        "- a\n\u{3000}\u{3000}\u{3000}🦀",
        "😀😀😀😀😀😀",
        "| 🦀🦀🦀 | é |\n|---|---|\n| one | two |\n| three | four |\n",
    ] {
        for limit in 4..=input.len() {
            checked(input, limit);
        }
    }
    assert_eq!(split("🦀é🦀", 4), ["🦀", "é", "🦀"]);
}

/// Small inputs found by comparing the chunker with altered copies of itself. Each one
/// depends on a condition that no other test notices.
const SMALL_CASES: &[(&str, usize, &[&str])] = &[
    ("b c\n\n", 2, &["b ", "c\n", "\n"]),
    (
        "===\né\r\n- >```abcdefghij`",
        6,
        &["===\né", "\r\n", "- >", "``", "> `abc", "> defg", "> hij`"],
    ),
    (
        "- 日本<!--\na~~~-->\r\n\n\n",
        15,
        &["- 日本", "- <!--\n", "- a~~~-->\r\n\n\n"],
    ),
    ("a\n\n===\n---\n  ", 6, &["a\n\n", "===\n--", "-\n  "]),
    (
        "  - 日本<!--\n\t---\n",
        8,
        &["  - 日", "-   本", "-   <!", "--\n\t---\n"],
    ),
    (
        "10. </pre>\n\n\tb c***",
        10,
        &["10. </pre>", "\n\n\tb c***"],
    ),
    ("\n><!--\r\n-   \\", 6, &["\n", "><!--", "\r\n", "-   \\"]),
    ("10. \\\r\n<!--\t🦀", 5, &["10. \\", "\r\n", "<!--\t", "🦀"]),
    (
        "\t10. --><!--\r\nb ca",
        10,
        &["\t10. ", "-->", "<!--\r\nb ca"],
    ),
    ("a\n-->", 4, &["a\n", "-->"]),
    ("a\na```", 5, &["a\n", "a```"]),
    ("- \n\t-->\n", 4, &["- \n", "\t-->", "\n"]),
    ("<b\n|\r\n===\n", 6, &["<b\n|\r\n", "===\n"]),
    ("- <b\t\n10. ", 9, &["- <b\t\n", "10. "]),
    (">     \t```sh", 6, &[">     ", "\t```sh"]),
    (
        "```a\r\n\n1. > ```",
        12,
        &[
            "```a\r\n\n1\n```",
            "```\n. \n```",
            "```\n> \n```",
            "```\n```",
        ],
    ),
    (
        "===\n<!--    ---\n-->b c",
        16,
        &["===\n", "<!--    ---\n-->b", " c"],
    ),
    (
        "\\</pre>a<div>\n\n\t===\n***",
        21,
        &["\\</pre>a<div>\n\n", "\t===\n***"],
    ),
    (
        "- \t<br>\n  \t  \n  \t<search>\n  \t>>\n\n",
        11,
        &[
            "- \t<br>\n",
            "  -  \t  \n",
            "  -\n  \t<sea",
            "-   rch>\n",
            "  -\n  \t>>\n\n",
        ],
    ),
    (
        "\n\n</pre>\n\nb c===\n> >> <!--def gh- ",
        11,
        &["\n\n</pre>\n\n", "b c===\n", "> >> <!--de", "f gh- "],
    ),
    (
        "- Run this:\n\n   ~~~\n   # note\n   ~~~\n",
        20,
        &[
            "- Run this:\n\n",
            "-\n   ~~~\n   ~~~",
            "-\n   ~~~\n   #\n   ~~~",
            "- ~~~\n    not\n   ~~~",
            "- ~~~\n   e\n   ~~~\n",
        ],
    ),
    (
        "===\n> </pre><pre>> >```sh# \t`-->~~~***def gh",
        25,
        &["===\n> </pre><pre>> ", ">```sh# \t`-->~~~***def gh"],
    ),
    (
        "\n\nabcdefghij🦀> - ```def gh    # a\n\n\n-   ```日本",
        24,
        &[
            "\n\nabcdefghij🦀> - ",
            "```def gh    # a\n\n\n-\n```",
            "-   ```\n       ```",
            "-   ```\n    日\n    ```",
            "-   ```\n    本\n    ```",
        ],
    ),
    ("\n\r\n- # x\n\\", 6, &["\n\r\n- #", " x\n\\"]),
    ("* a\n  2. ~~~", 7, &["* a\n", "*\n  2. ", "~~~\n~~~"]),
    ("* \n  é🦀", 6, &["* \n  ", "* é", "* 🦀"]),
    ("- 日本\na\n* ", 7, &["- 日", "- 本\na", "\n* "]),
    ("\n- é\n\n\t  `", 5, &["\n", "- é\n", "\n\t  `"]),
    ("\n- <b>\r\n\t> ", 6, &["\n", "- <b>", "\r\n\t> "]),
    ("  1. \\\n    > ", 6, &["  1. \\", "\n", "    > "]),
    ("- - \n\n\n\t`", 5, &["- - \n", "\n\n\t`"]),
    ("* \\\n\t2. > ", 7, &["* \\\n\t2.", " > "]),
    ("`\n   a", 5, &["`\n", "   a"]),
    ("<b>\n\t<b>", 5, &["<b>\n\t", "<b>"]),
    ("\\\na\r\n\ta", 5, &["\\\n", "a\r\n\ta"]),
    ("b c\n\t\\", 4, &["b c\n", "\t\\"]),
    ("- <!--\n\n", 6, &["- <!--", "\n\n"]),
    ("- \\# xa\n  - ", 6, &["- \\# ", "- xa\n", "-\n  - "]),
    ("a\n\t* \\", 4, &["a\n\t*", " \\"]),
    (
        "\\\n```\n\n```~~~",
        12,
        &["\\\n", "```\n\n```", "```\n```~\n```", "```\n~~\n```"],
    ),
    ("`<!--\n---", 7, &["`", "<!--\n", "---"]),
    ("a\né<b>", 5, &["a\n", "é<b>"]),
    ("`\na`é", 5, &["`\n", "a`é"]),
    ("é</b>", 4, &["é", "</b>"]),
    ("\n  10. `\n\ta", 8, &["\n", "  10. `\n", "\ta"]),
    ("\n* `\n\t`", 4, &["\n", "* `\n", "\t`"]),
    (
        "3456789\n- > 3) 1.\r\n    >\r  >     ` \n\n    a",
        24,
        &[
            "3456789\n- > 3) 1.\r\n",
            "-\n    >\r  >     ` \n\n    ",
            "- a",
        ],
    ),
];

#[test]
fn choices_at_small_limits_are_stable() {
    for (input, limit, expected) in SMALL_CASES {
        assert_eq!(split(input, *limit), *expected, "{input:?}, limit {limit}");
    }
}

#[test]
fn a_line_nested_too_deep_gets_its_own_chunk() {
    let deep = format!("{}x\n", "> ".repeat(33));
    let input = format!("one\n{deep}two\n\nthree\n");
    assert_eq!(split(&input, 70), ["one\n", &deep, "two\n\nthree\n"]);
    // It exactly fits here, and is cut when it does not.
    assert_eq!(split(&input, 68)[1], deep);
    assert!(split(&input, 67)[1].len() < deep.len());
}

#[test]
fn repeated_comments_do_not_shrink_every_chunk() {
    for line in ["a <!-- b\n", "# ><!--\n``", "<!--\n> a <!--\n"] {
        let input = format!("> {}", line.repeat(200));
        let chunks = split(&input, 400).len();
        assert!(chunks <= 16, "{line:?}: {chunks} chunks");
    }
}

#[test]
fn a_long_fence_cannot_multiply_the_output() {
    let code = "some code here\n".repeat(2000);
    let document = |fence: usize| format!("{}\n{code}", "`".repeat(fence));
    // Each chunk adds the fence and a line break twice, and keeps an eighth for the code.
    let widest = document(125);
    assert_eq!(
        chunk_str_markdown(&widest, 287).unwrap_err(),
        MarkdownChunkError::LimitTooSmall {
            offset: 0,
            required: 288,
            limit: 287
        }
    );
    let rendered = split(&widest, 288).concat().len();
    assert!(rendered < 10 * widest.len(), "{rendered} bytes");
    // Ordinary fences add next to nothing.
    assert!(split(&document(3), 288).concat().len() < widest.len() + widest.len() / 20);
}

#[test]
fn errors_come_before_any_chunk() {
    assert_eq!(
        chunk_str_markdown("", 0).unwrap_err(),
        MarkdownChunkError::ZeroLimit
    );
    assert_eq!(chunk_str_markdown("", 1).unwrap().count(), 0);
    assert_eq!(
        chunk_str_markdown("aé", 1).unwrap_err(),
        MarkdownChunkError::LimitTooSmall {
            offset: 1,
            required: 2,
            limit: 1
        }
    );
    let text = "text\n\n```\ncode\nmore\n```\n";
    let error = chunk_str_markdown(text, 11).unwrap_err();
    assert_eq!(
        error,
        MarkdownChunkError::LimitTooSmall {
            offset: 6,
            required: 12,
            limit: 11
        }
    );
    assert_eq!(
        error.to_string(),
        "text at byte offset 6 needs 12 bytes, exceeding the 11-byte chunk limit"
    );
    assert!(checked(text, 12).is_some());
    // A document that fits whole needs no room to split.
    assert_eq!(
        chunk_str_markdown("```\n```", 6).unwrap_err(),
        MarkdownChunkError::LimitTooSmall {
            offset: 0,
            required: 7,
            limit: 6
        }
    );
    assert!(checked("```\n```", 7).is_some());

    let mut bytes = b"```\na".to_vec();
    bytes.push(0xff);
    let bytes = bytes.as_slice();
    let invalid = std::str::from_utf8(bytes).unwrap_err();
    assert_eq!(
        chunk_utf8_markdown(bytes, 1).unwrap_err(),
        MarkdownChunkError::InvalidUtf8(invalid)
    );
    assert_eq!(
        chunk_utf8_markdown(bytes, 0).unwrap_err(),
        MarkdownChunkError::ZeroLimit
    );
}

#[test]
fn short_destinations_are_untouched_and_debug_hides_text() {
    let mut chunks = chunk_str_markdown("```secret\nsecret\nsecret\n```", 24).unwrap();
    assert!(!format!("{chunks:?}").contains("secret"));
    assert!(format!("{chunks:?}").contains("remaining_bytes: 27,"));
    let chunk = chunks.next().unwrap();
    assert!(format!("{chunks:?}").contains("remaining_bytes: 10,"));
    assert!(chunk.closes_fence() && !chunk.reopens_fence());
    assert!(!format!("{chunk:?}").contains("secret"));
    let mut short = vec![7; chunk.rendered_len() - 1];
    assert_eq!(chunk.write_into(&mut short), None);
    assert!(short.iter().all(|&byte| byte == 7));
    assert!(chunks.next().unwrap().reopens_fence());
}
