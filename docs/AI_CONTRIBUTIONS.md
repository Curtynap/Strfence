# AI contributions

Strfence welcomes changes made with AI tools. Most of this repository's recent
work was produced that way. This page says what a contributor has to do, and
how maintainers sort and review the result.

## Rules

1. **Disclose it.** Every pull request says whether an AI tool generated or
   assisted the change. If one did, name the tool and say what it did. The
   [pull request template](../.github/PULL_REQUEST_TEMPLATE.md) has a section
   for this. Spelling fixes and single-line editor completions do not count.
2. **Meet the same bar.** AI output gets no discount and no extra hurdles. It
   has to pass the [verification matrix](../CONTRIBUTING.md#verify-a-change):
   rustfmt, Clippy, the Rust, C and Python suites, the `dev/` suite and the
   privacy scan. The core stays `#![no_std]`, `#![forbid(unsafe_code)]`,
   dependency-free and allocation-free.
3. **Own every line.** The person who opens the pull request has read and
   understood the whole diff, has run the checks themselves, and has the right
   to submit it under the [MIT](../LICENSE-MIT) and
   [Apache 2.0](../LICENSE-APACHE) licenses. "The tool wrote it" does not
   answer a review question.
4. **One focused change at a time.** Maintainers may close undisclosed or
   mass-produced AI output without a review. That includes near-duplicate pull
   requests, unrequested rewrites, and issues that describe a bug nobody has
   reproduced.

## Labels

Maintainers apply one label to each pull request that used an AI tool.

| Label | Use it when |
| --- | --- |
| `ai-generated` | A tool produced a substantial part of the change |
| `ai-assisted` | A person wrote the change with help from a tool |

If it is unclear which applies, use `ai-generated`. A pull request with neither
label either used no AI tool or has not been triaged yet.

## Commit trailer

Add a trailer to each commit that an AI tool helped with:

```text
Assisted-by: <tool>
```

`Assisted-by` is the trailer this project searches for. Some tools also add
their own `Co-authored-by` line. You can keep it, but it does not replace
`Assisted-by` or the disclosure in the pull request.

The [privacy scan](../dev/README.md#privacy-checks) also reads commit messages,
and it can reject a tool name that matches a private term. If that happens,
write `Assisted-by: AI` and name the tool in the pull request instead.

## Triage for maintainers

These searches split the queue:

| Search | Result |
| --- | --- |
| `is:pr is:open label:ai-generated` | Review these with the most care |
| `is:pr is:open label:ai-assisted` | Person-led changes |
| `is:pr is:open -label:ai-generated -label:ai-assisted` | No AI tool used, or not triaged yet |

To see the commits, run `git log --grep='^Assisted-by:'`.

Work through each pull request in this order, and stop at the first failure:

1. **Disclosure.** The AI section is filled in and agrees with the diff and the
   commit trailers. If it is blank, ask once. If it stays blank, close the pull
   request.
2. **Scope.** It makes one change, and that change solves a real problem.
3. **Checks.** Every required check is green. Do not review code that fails.
4. **Claims.** Reproduce the main claim. For a bug fix, confirm that the new
   test fails without the fix.
5. **Code.** Spend the most time where a plausible-looking change does the most
   harm:
   - UTF-8 and UTF-16 boundaries, suffix reservation and truncation flags
   - `unsafe` code and pointer contracts in `bindings/c/`
   - error, `Debug` and log output that could contain application text
   - tests that restate the implementation instead of checking it
   - new dependencies, and edits that loosen a check to make it pass
