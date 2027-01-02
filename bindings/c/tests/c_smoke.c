#include "strfence.h"

#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>

typedef struct ChunkCollect {
    uint8_t buf[64];
    size_t len;
    size_t count;
} ChunkCollect;

static void on_chunk(const uint8_t *chunk, size_t chunk_len, void *user_data) {
    ChunkCollect *acc = (ChunkCollect *)user_data;
    assert(chunk != NULL);
    assert(chunk_len > 0);
    assert(acc->len + chunk_len <= sizeof(acc->buf));
    memcpy(acc->buf + acc->len, chunk, chunk_len);
    acc->len += chunk_len;
    acc->count += 1;
}

/* Filler for the trusted-variant asserts. It is file-scope static rather than an automatic
 * array in `main` because the MSVC-linked smoke executable has a 1 MiB default stack on the
 * Windows CI leg, and a few KiB are enough to show the whole-buffer validation cost. */
static uint8_t trusted_filler[8192];

/* Field-for-field comparison: `StrfenceClampResult` has padding after `was_truncated`. */
static int same_clamp(const StrfenceClampResult *a, const StrfenceClampResult *b) {
    return a->retained_len == b->retained_len && a->original_len == b->original_len &&
           a->dropped_bytes == b->dropped_bytes && a->was_truncated == b->was_truncated;
}

int main(void) {
    /* Diagnostics: the library reports the header's version, every enumerator names itself,
     * a code outside the enum is a defined "UNKNOWN" rather than undefined behaviour, and
     * the C codes behind the names are pinned. */
    assert(strcmp(strfence_version(), STRFENCE_VERSION_STRING) == 0);
    assert(strcmp(strfence_status_name(STRFENCE_STATUS_OK), "OK") == 0);
    assert(strcmp(strfence_status_name(STRFENCE_STATUS_NULL_POINTER), "NULL_POINTER") == 0);
    assert(strcmp(strfence_status_name(STRFENCE_STATUS_LENGTH_OVERFLOW), "LENGTH_OVERFLOW") == 0);
    assert(strcmp(strfence_status_name(STRFENCE_STATUS_INVALID_ARGUMENT), "INVALID_ARGUMENT") == 0);
    assert(strcmp(strfence_status_name(STRFENCE_STATUS_INVALID_UTF8), "INVALID_UTF8") == 0);
    assert(strcmp(strfence_status_name(STRFENCE_STATUS_ZERO_LIMIT), "ZERO_LIMIT") == 0);
    assert(strcmp(strfence_status_name(STRFENCE_STATUS_CHARACTER_TOO_WIDE), "CHARACTER_TOO_WIDE") == 0);
    assert(strcmp(strfence_status_name(STRFENCE_STATUS_BUFFER_TOO_SMALL), "BUFFER_TOO_SMALL") == 0);
    assert(strcmp(strfence_status_name(STRFENCE_STATUS_OFFSET_OVERFLOW), "OFFSET_OVERFLOW") == 0);
    assert(strcmp(strfence_status_name(STRFENCE_STATUS_STREAM_FINISHED), "STREAM_FINISHED") == 0);
    assert(strcmp(strfence_status_name(STRFENCE_STATUS_INTERNAL_ERROR), "INTERNAL_ERROR") == 0);
    assert(strcmp(strfence_status_name(STRFENCE_STATUS_LIMIT_TOO_SMALL), "LIMIT_TOO_SMALL") == 0);
    assert(strcmp(strfence_status_name(12), "UNKNOWN") == 0);
    assert(strcmp(strfence_status_name((uint32_t)-1), "UNKNOWN") == 0);
    assert(strcmp(strfence_status_name(UINT32_MAX), "UNKNOWN") == 0);
    assert(STRFENCE_STATUS_INVALID_ARGUMENT == 3);
    assert(STRFENCE_STATUS_ZERO_LIMIT == 5);
    assert(STRFENCE_STATUS_OFFSET_OVERFLOW == 8);
    assert(STRFENCE_STATUS_STREAM_FINISHED == 9);
    assert(STRFENCE_STATUS_INTERNAL_ERROR == 10);
    assert(STRFENCE_STATUS_LIMIT_TOO_SMALL == 11);

    /* Core truncate & suffix + error details */
    {
        const uint8_t cafe[] = { 'c', 'a', 'f', 0xC3, 0xA9, ' ', 'w', 'o', 'r', 'l', 'd' };
        StrfenceClampResult res;
        StrfenceUtf8Error err;

        assert(strfence_truncate_utf8(cafe, sizeof(cafe), 4, &res, &err) == STRFENCE_STATUS_OK);
        assert(res.retained_len == 3);
        assert(res.original_len == sizeof(cafe));
        assert(res.dropped_bytes == sizeof(cafe) - 3);
        assert(res.was_truncated);

        assert(strfence_clamp_utf8_for_suffix(cafe, sizeof(cafe), 7, 3, &res, &err) == STRFENCE_STATUS_OK);
        assert(res.retained_len == 3);
        assert(res.was_truncated);

        const uint8_t bad[] = { 'o', 'k', 0xFF };
        assert(strfence_truncate_utf8(bad, sizeof(bad), 1, &res, &err) == STRFENCE_STATUS_INVALID_UTF8);
        assert(err.valid_up_to == 2);
        assert(err.error_len == 1);
        assert(!err.is_incomplete);

        const uint8_t eof[] = { 'o', 'k', 0xF0, 0x9F };
        assert(strfence_truncate_utf8(eof, sizeof(eof), 1, &res, &err) == STRFENCE_STATUS_INVALID_UTF8);
        assert(err.valid_up_to == 2);
        assert(err.error_len == 0);
        assert(err.is_incomplete);

        /* Strict null & length overflow */
        assert(strfence_truncate_utf8(NULL, 0, 4, &res, &err) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_truncate_utf8(cafe, SIZE_MAX, 4, &res, &err) == STRFENCE_STATUS_LENGTH_OVERFLOW);
    }

    /* Lossless chunk cursor */
    {
        const uint8_t text[] = { 'c', 'a', 'f', 0xC3, 0xA9, '!' };
        StrfenceChunkCursor cursor;
        StrfenceChunkError cerr;
        StrfenceChunkSpan span;
        bool has_chunk = false;

        assert(strfence_chunk_utf8_init(&cursor, text, sizeof(text), 4, &cerr) == STRFENCE_STATUS_OK);
        uint8_t rebuilt[16];
        size_t pos = 0;
        size_t count = 0;
        for (;;) {
            assert(strfence_chunk_cursor_next(&cursor, &span, &has_chunk) == STRFENCE_STATUS_OK);
            if (!has_chunk) {
                break;
            }
            assert(span.len > 0 && span.len <= 4);
            memcpy(rebuilt + pos, span.ptr, span.len);
            pos += span.len;
            count += 1;
        }
        assert(count == 2);
        assert(pos == sizeof(text));
        assert(memcmp(rebuilt, text, sizeof(text)) == 0);

        const uint8_t crab[] = { 'G', 'o', 0xF0, 0x9F, 0xA6, 0x80, '!' };
        assert(strfence_chunk_utf8_init(&cursor, crab, sizeof(crab), 3, &cerr) == STRFENCE_STATUS_CHARACTER_TOO_WIDE);
        assert(cerr.offset == 2);
        assert(cerr.required == 4);
        assert(cerr.limit == 3);
    }

    /* Streaming validator */
    {
        StrfenceUtf8Validator *val = strfence_utf8_validator_new();
        assert(val != NULL);
        const uint8_t part1[] = { 'o', 'k', 0xF0, 0x9F };
        const uint8_t part2[] = { 0xA6, 0x80, '!' };
        StrfenceStreamUtf8Error serr;
        uint64_t total = 0;

        assert(strfence_utf8_validator_push(val, part1, sizeof(part1), &serr) == STRFENCE_STATUS_OK);
        assert(strfence_utf8_validator_total_bytes(val, &total) == STRFENCE_STATUS_OK);
        assert(total == 4);
        assert(strfence_utf8_validator_push(val, part2, sizeof(part2), &serr) == STRFENCE_STATUS_OK);
        assert(strfence_utf8_validator_finish(val, &total, &serr) == STRFENCE_STATUS_OK);
        assert(total == 7);
        strfence_utf8_validator_free(val);
    }

    /* Streaming clamper */
    {
        StrfenceStreamClamper *clamper = strfence_stream_clamper_new(4);
        assert(clamper != NULL);
        StrfenceStreamUtf8Error serr;
        StrfenceStreamClampResult sres;
        const uint8_t p1[] = { 'c', 'a', 'f', 0xC3 };
        const uint8_t p2[] = { 0xA9, ' ', 'o', 'k' };

        assert(strfence_stream_clamper_push(clamper, p1, sizeof(p1), &serr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_push(clamper, p2, sizeof(p2), &serr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_finish(clamper, &sres, &serr) == STRFENCE_STATUS_OK);
        assert(sres.retained_len == 3);
        assert(sres.original_len == 8);
        assert(sres.dropped_bytes == 5);
        assert(sres.was_truncated);
        assert(sres.retained_prefix_bytes == 3 && !sres.suffix_applied);

        const uint8_t *dptr = NULL;
        size_t dlen = 0;
        assert(strfence_stream_clamper_data(clamper, &dptr, &dlen) == STRFENCE_STATUS_OK);
        assert(dlen == 3 && memcmp(dptr, "caf", 3) == 0);
        strfence_stream_clamper_free(clamper);

        /* With a suffix, `retained_len` is the whole text and `retained_prefix_bytes` the stream
         * bytes in it. */
        StrfenceStatus cst = STRFENCE_STATUS_INTERNAL_ERROR;
        StrfenceUtf8Error suffix_err;
        clamper = strfence_stream_clamper_new_with_suffix(7, (const uint8_t *)"...", 3, &cst, &suffix_err);
        assert(clamper != NULL && cst == STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_push(clamper, p1, sizeof(p1), &serr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_push(clamper, p2, sizeof(p2), &serr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_finish(clamper, &sres, &serr) == STRFENCE_STATUS_OK);
        assert(sres.retained_len == 6 && sres.retained_prefix_bytes == 3 && sres.suffix_applied);
        assert(sres.original_len == 8 && sres.dropped_bytes == 5 && sres.was_truncated);
        assert(strfence_stream_clamper_data(clamper, &dptr, &dlen) == STRFENCE_STATUS_OK);
        assert(dlen == 6 && memcmp(dptr, "caf...", 6) == 0);
        strfence_stream_clamper_free(clamper);

        const uint8_t bad_suffix[] = { '.', 0xFF };
        assert(strfence_stream_clamper_new_with_suffix(7, bad_suffix, 2, &cst, &suffix_err) == NULL);
        assert(cst == STRFENCE_STATUS_INVALID_UTF8 && suffix_err.valid_up_to == 1);
        assert(strfence_stream_clamper_new_with_suffix(7, NULL, 0, &cst, NULL) == NULL);
        assert(cst == STRFENCE_STATUS_NULL_POINTER);
    }

    /* Streaming chunker (callback + pull + recover) */
    {
        StrfenceStatus st = STRFENCE_STATUS_OK;
        StrfenceStreamChunkError scerr;
        StrfenceStreamChunker *chunker = strfence_stream_chunker_new(4, &st, &scerr);
        assert(chunker != NULL && st == STRFENCE_STATUS_OK);

        ChunkCollect acc;
        memset(&acc, 0, sizeof(acc));
        const uint8_t c1[] = { 'c', 'a', 'f', 0xC3 };
        const uint8_t c2[] = { 0xA9, '!' };
        assert(strfence_stream_chunker_push(chunker, c1, sizeof(c1), on_chunk, &acc, &scerr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_chunker_flush(chunker, on_chunk, &acc, &scerr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_chunker_push(chunker, c2, sizeof(c2), on_chunk, &acc, &scerr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_chunker_finish(chunker, on_chunk, &acc, &scerr) == STRFENCE_STATUS_OK);
        assert(acc.count == 2 && acc.len == 6);
        assert(memcmp(acc.buf, "caf\xC3\xA9!", 6) == 0);
        strfence_stream_chunker_free(chunker);

        StrfenceStreamChunker *pull = strfence_stream_chunker_new(4, &st, &scerr);
        assert(pull != NULL);
        const uint8_t bad_stream[] = { 'a', 'b', 'c', 'd', 'e', 'f', 0xFF };
        assert(strfence_stream_chunker_push(pull, bad_stream, sizeof(bad_stream), NULL, NULL, &scerr) ==
               STRFENCE_STATUS_INVALID_UTF8);
        assert(scerr.utf8.valid_up_to == 6);

        const uint8_t *ptr = NULL;
        size_t len = 0;
        bool has = false;
        assert(strfence_stream_chunker_next_chunk(pull, &ptr, &len, &has) == STRFENCE_STATUS_OK);
        assert(has && len == 4 && memcmp(ptr, "abcd", 4) == 0);
        assert(strfence_stream_chunker_recover(pull, &ptr, &len, &has) == STRFENCE_STATUS_OK);
        assert(has && len == 2 && memcmp(ptr, "ef", 2) == 0);
        assert(strfence_stream_chunker_recover(pull, &ptr, &len, &has) == STRFENCE_STATUS_OK);
        assert(!has);
        strfence_stream_chunker_free(pull);
    }

    /* Preview, UTF-16, JSON, CSV, URL, XML, CStr, Hygiene */
    {
        StrfenceUtf8Error err;
        StrfenceClampResult cres;
        const uint8_t lines[] = "alpha\r\nbeta\r\ngamma";
        assert(strfence_preview_clamp_lines(lines, sizeof(lines) - 1, 9, &cres, &err) == STRFENCE_STATUS_OK);
        assert(cres.retained_len == 5);
        assert(strfence_preview_clamp_max_lines(lines, sizeof(lines) - 1, 2, 100, &cres, &err) == STRFENCE_STATUS_OK);
        assert(cres.retained_len == 11);
        /* All 18 bytes fit, but the third line does not: room for the suffix is still reserved. */
        assert(strfence_preview_clamp_max_lines_for_suffix(lines, sizeof(lines) - 1, 2, 100, 3, &cres, &err) ==
               STRFENCE_STATUS_OK);
        assert(cres.retained_len == 11 && cres.dropped_bytes == 7 && cres.was_truncated);
        assert(strfence_preview_clamp_max_lines_for_suffix(lines, sizeof(lines) - 1, 2, 13, 3, &cres, &err) ==
               STRFENCE_STATUS_OK);
        assert(cres.retained_len == 5);
        assert(strfence_preview_clamp_max_lines_for_suffix(lines, sizeof(lines) - 1, 3, 18, 3, &cres, &err) ==
               STRFENCE_STATUS_OK);
        assert(cres.retained_len == 18 && !cres.was_truncated);

        const uint8_t words[] = "hello world!";
        assert(strfence_preview_clamp_words_for_suffix(words, sizeof(words) - 1, 10, 3, &cres, &err) ==
               STRFENCE_STATUS_OK);
        assert(cres.retained_len == 5);

        const uint8_t u16_in[] = { 'a', 0xF0, 0x9F, 0xA6, 0x80, 'b' };
        size_t u16_units = 0;
        StrfenceUtf16ClampResult u16_res;
        assert(strfence_utf16_len(u16_in, sizeof(u16_in), &u16_units, &err) == STRFENCE_STATUS_OK);
        assert(u16_units == 4);
        assert(strfence_utf16_clamp(u16_in, sizeof(u16_in), 2, &u16_res, &err) == STRFENCE_STATUS_OK);
        assert(u16_res.retained_len == 1 && u16_res.utf16_len == 1);

        uint8_t out[32];
        StrfenceEscapedWriteResult jw;
        assert(strfence_json_write_into(out, 4, (const uint8_t *)"a\"b", 3, &jw, &err) == STRFENCE_STATUS_OK);
        assert(jw.written_bytes == 4 && memcmp(out, "a\\\"b", 4) == 0);

        StrfenceCsvWriteResult cw;
        assert(strfence_csv_write_into(out, 5, (const uint8_t *)"a\"b", 3, &cw, &err) == STRFENCE_STATUS_OK);
        assert(cw.written_bytes == 5 && cw.quoted && memcmp(out, "\"a\"\"\"", 5) == 0);

        StrfenceUrlWriteResult uw;
        assert(strfence_url_write_into(out, 6, (const uint8_t *)"a b", 3, &uw, &err) == STRFENCE_STATUS_OK);
        assert(uw.written_bytes == 5 && memcmp(out, "a%20b", 5) == 0);

        StrfenceXmlWriteResult xw;
        assert(strfence_xml_write_into(out, 7, (const uint8_t *)"a&b", 3, &xw, &err) == STRFENCE_STATUS_OK);
        assert(xw.written_bytes == 7 && memcmp(out, "a&amp;b", 7) == 0);

        StrfenceCStrWriteResult cstr_w;
        assert(strfence_cstr_write_prefix(out, 5, (const uint8_t *)"caf\xC3\xA9", 5, &cstr_w, &err) ==
               STRFENCE_STATUS_OK);
        assert(cstr_w.nul_terminated && cstr_w.written_bytes == 3);
        assert(strcmp((const char *)out, "caf") == 0);

        /* NUL-fenced plan: the stop reason separates a `\0` stop from a byte-cap stop. */
        StrfenceUntilNulPlan nul_plan;
        assert(strfence_cstr_clamp_until_nul_plan((const uint8_t *)"ab\0c", 4, 10, &nul_plan, &err) ==
               STRFENCE_STATUS_OK);
        assert(nul_plan.retained_len == 2 && nul_plan.original_len == 4 && nul_plan.dropped_bytes == 2);
        assert(nul_plan.was_truncated && nul_plan.stopped_at_nul);
        assert(strfence_cstr_clamp_until_nul_plan((const uint8_t *)"abcdef", 6, 2, &nul_plan, &err) ==
               STRFENCE_STATUS_OK);
        assert(nul_plan.retained_len == 2 && nul_plan.was_truncated && !nul_plan.stopped_at_nul);
        /* A `\0` exactly at the cap counts as a NUL stop. */
        assert(strfence_cstr_clamp_until_nul_plan((const uint8_t *)"ab\0c", 4, 2, &nul_plan, &err) ==
               STRFENCE_STATUS_OK);
        assert(nul_plan.retained_len == 2 && nul_plan.stopped_at_nul);

        /* Suffix reservation follows a capacity stop only. */
        assert(strfence_cstr_clamp_until_nul_for_suffix((const uint8_t *)"abcdefghij", 10, 8, 3, &nul_plan, &err) ==
               STRFENCE_STATUS_OK);
        assert(nul_plan.retained_len == 5 && nul_plan.retained_len + 3 <= 8);
        assert(nul_plan.was_truncated && !nul_plan.stopped_at_nul);
        assert(strfence_cstr_clamp_until_nul_for_suffix((const uint8_t *)"abcdef\0gh", 9, 8, 3, &nul_plan, &err) ==
               STRFENCE_STATUS_OK);
        assert(nul_plan.retained_len == 6 && nul_plan.stopped_at_nul);

        /* Suffix write: "a🦀b" into 5 bytes with "..." -> "a...\0"; the suffix counts in
         * written_bytes but not in retained_prefix_bytes / dropped_bytes. */
        assert(strfence_cstr_write_prefix_for_suffix(out, 5, (const uint8_t *)"a\xF0\x9F\xA6\x80" "b", 6,
                                                     (const uint8_t *)"...", 3, &cstr_w, &err) == STRFENCE_STATUS_OK);
        assert(memcmp(out, "a...\0", 5) == 0);
        assert(cstr_w.written_bytes == 4 && cstr_w.retained_prefix_bytes == 1 && cstr_w.dropped_bytes == 5);
        assert(cstr_w.nul_terminated && cstr_w.was_truncated && cstr_w.suffix_applied && !cstr_w.truncated_at_nul);
        /* An interior `\0` that fits is a NUL stop: no suffix. */
        assert(strfence_cstr_write_prefix_for_suffix(out, 8, (const uint8_t *)"ab\0cd", 5, (const uint8_t *)"...", 3,
                                                     &cstr_w, &err) == STRFENCE_STATUS_OK);
        assert(memcmp(out, "ab\0", 3) == 0 && cstr_w.written_bytes == 2);
        assert(cstr_w.truncated_at_nul && !cstr_w.suffix_applied);
        /* A suffix longer than the payload cap leaves an empty prefix and is omitted. */
        assert(strfence_cstr_write_prefix_for_suffix(out, 5, (const uint8_t *)"abcdef", 6, (const uint8_t *)".....", 5,
                                                     &cstr_w, &err) == STRFENCE_STATUS_OK);
        assert(out[0] == 0 && cstr_w.written_bytes == 0 && !cstr_w.suffix_applied && cstr_w.nul_terminated);
        /* An empty suffix equals strfence_cstr_write_prefix; a `\0` in the suffix is refused. */
        assert(strfence_cstr_write_prefix_for_suffix(out, 5, (const uint8_t *)"caf\xC3\xA9", 5, (const uint8_t *)"", 0,
                                                     &cstr_w, &err) == STRFENCE_STATUS_OK);
        assert(cstr_w.written_bytes == 3 && !cstr_w.suffix_applied && cstr_w.retained_prefix_bytes == 3);
        assert(strfence_cstr_write_prefix_for_suffix(out, 8, (const uint8_t *)"ab", 2, (const uint8_t *)".\0.", 3,
                                                     &cstr_w, &err) == STRFENCE_STATUS_INVALID_ARGUMENT);
        assert(strfence_cstr_write_prefix_for_suffix(out, 8, (const uint8_t *)"ab", 2, (const uint8_t *)"\xFF", 1,
                                                     &cstr_w, &err) == STRFENCE_STATUS_INVALID_UTF8);

        StrfenceNulSanitizedWriteResult nul_w;
        const uint8_t nul_in[] = { 'a', 0, 'b' };
        assert(strfence_cstr_write_nul_sanitized(out, sizeof(out), nul_in, sizeof(nul_in), true, &nul_w, &err) ==
               STRFENCE_STATUS_OK);
        assert(nul_w.had_nul && nul_w.nul_terminated && nul_w.written_bytes == 5);
        assert(memcmp(out, "a\xEF\xBF\xBD" "b\0", 6) == 0);

        bool found = false;
        StrfenceHygieneMatch hm;
        const uint8_t bidi[] = { 'x', 0xE2, 0x80, 0xAE, 'y' };
        assert(strfence_hygiene_contains_bidi_control(bidi, sizeof(bidi), &found, &err) == STRFENCE_STATUS_OK);
        assert(found);
        assert(strfence_hygiene_first_bidi_control(bidi, sizeof(bidi), &hm, &err) == STRFENCE_STATUS_OK);
        assert(hm.found && hm.byte_offset == 1 && hm.codepoint == 0x202E);

        const uint8_t bare_cr[] = { 'o', 'k', '\r', 'x' };
        assert(strfence_hygiene_contains_bare_cr(bare_cr, sizeof(bare_cr), &found, &err) == STRFENCE_STATUS_OK);
        assert(found);
        assert(strfence_hygiene_first_bare_cr(bare_cr, sizeof(bare_cr), &hm, &err) == STRFENCE_STATUS_OK);
        assert(hm.found && hm.byte_offset == 2 && hm.codepoint == '\r');
    }


    /* Core parity additions: floor_char_boundary & scalar-count clamping */
    {
        StrfenceUtf8Error err;
        size_t boundary = 0;
        const uint8_t cafe[] = "caf\xC3\xA9";
        assert(strfence_floor_char_boundary(cafe, 5, 4, &boundary, &err) == STRFENCE_STATUS_OK);
        assert(boundary == 3);
        assert(strfence_floor_char_boundary(cafe, 5, 99, &boundary, &err) == STRFENCE_STATUS_OK);
        assert(boundary == 5);
        assert(strfence_floor_char_boundary(cafe, 5, 0, &boundary, &err) == STRFENCE_STATUS_OK);
        assert(boundary == 0);
        const uint8_t crab[] = "\xF0\x9F\xA6\x80";
        assert(strfence_floor_char_boundary(crab, 4, 2, &boundary, &err) == STRFENCE_STATUS_OK);
        assert(boundary == 0);
        const uint8_t bad[] = { 'o', 'k', 0xFF };
        assert(strfence_floor_char_boundary(bad, 3, 1, &boundary, &err) == STRFENCE_STATUS_INVALID_UTF8);
        assert(err.valid_up_to == 2);
        assert(strfence_floor_char_boundary(NULL, 0, 1, &boundary, &err) == STRFENCE_STATUS_NULL_POINTER);

        StrfenceClampResult cr;
        const uint8_t scalars[] = "a\xC3\xA9\xE2\x82\xAC\xF0\x9F\xA6\x80z";
        assert(strfence_clamp_chars(scalars, 11, 3, &cr, &err) == STRFENCE_STATUS_OK);
        assert(cr.retained_len == 6 && cr.original_len == 11 && cr.dropped_bytes == 5 && cr.was_truncated);
        assert(strfence_clamp_chars(scalars, 11, 0, &cr, &err) == STRFENCE_STATUS_OK);
        assert(cr.retained_len == 0);
        assert(strfence_clamp_chars(scalars, 11, 99, &cr, &err) == STRFENCE_STATUS_OK);
        assert(cr.retained_len == 11 && !cr.was_truncated);
        assert(strfence_clamp_chars_for_suffix(scalars, 11, 4, 3, &cr, &err) == STRFENCE_STATUS_OK);
        assert(cr.retained_len == 1 && cr.was_truncated);
        assert(strfence_clamp_chars_for_suffix(scalars, 11, 5, 3, &cr, &err) == STRFENCE_STATUS_OK);
        assert(cr.retained_len == 11 && !cr.was_truncated);
        assert(strfence_clamp_chars_for_suffix(scalars, 11, 2, 5, &cr, &err) == STRFENCE_STATUS_OK);
        assert(cr.retained_len == 0 && cr.was_truncated);
        assert(strfence_clamp_chars(bad, 3, 1, &cr, &err) == STRFENCE_STATUS_INVALID_UTF8);
    }

    /* Trusted variants: the whole-buffer validation is skipped, so a malformed last byte no
     * longer decides the answer, and on valid input every field matches the validating forms. */
    {
        StrfenceUtf8Error err;
        StrfenceClampResult res;
        StrfenceClampResult trusted;
        size_t boundary = 0;

        memset(trusted_filler, 'x', sizeof(trusted_filler));
        trusted_filler[sizeof(trusted_filler) - 1] = 0xFF;
        /* The validating forms scan all 8 KiB and reject the buffer for that one byte ... */
        assert(strfence_truncate_utf8(trusted_filler, sizeof(trusted_filler), 64, &res, &err) ==
               STRFENCE_STATUS_INVALID_UTF8);
        assert(err.valid_up_to == sizeof(trusted_filler) - 1);
        assert(strfence_floor_char_boundary(trusted_filler, sizeof(trusted_filler), 4, &boundary, &err) ==
               STRFENCE_STATUS_INVALID_UTF8);
        /* ... while the trusted forms answer from the bytes they need and never report it. */
        assert(strfence_truncate_utf8_trusted(trusted_filler, sizeof(trusted_filler), 64, &trusted) ==
               STRFENCE_STATUS_OK);
        assert(trusted.retained_len == 64 && trusted.original_len == sizeof(trusted_filler));
        assert(trusted.dropped_bytes == sizeof(trusted_filler) - 64 && trusted.was_truncated);
        assert(strfence_floor_char_boundary_trusted(trusted_filler, sizeof(trusted_filler), 4, &boundary) ==
               STRFENCE_STATUS_OK && boundary == 4);
        assert(strfence_cstr_clamp_until_nul_trusted(trusted_filler, sizeof(trusted_filler), 16, &trusted) ==
               STRFENCE_STATUS_OK && trusted.retained_len == 16);
        assert(strfence_clamp_chars_trusted(trusted_filler, sizeof(trusted_filler), 4, &trusted) ==
               STRFENCE_STATUS_OK && trusted.retained_len == 4);

        /* Parity on valid input: ASCII, accented text, and a truncated 4-byte scalar that
         * backs off to its own boundary. */
        const uint8_t ascii[] = "ascii text";
        assert(strfence_truncate_utf8(ascii, sizeof(ascii) - 1, 4, &res, &err) == STRFENCE_STATUS_OK);
        assert(strfence_truncate_utf8_trusted(ascii, sizeof(ascii) - 1, 4, &trusted) == STRFENCE_STATUS_OK);
        assert(same_clamp(&res, &trusted) && res.retained_len == 4);

        const uint8_t cafe[] = "caf\xC3\xA9";
        assert(strfence_truncate_utf8(cafe, 5, 4, &res, &err) == STRFENCE_STATUS_OK);
        assert(strfence_truncate_utf8_trusted(cafe, 5, 4, &trusted) == STRFENCE_STATUS_OK);
        assert(same_clamp(&res, &trusted) && res.retained_len == 3);
        assert(strfence_clamp_utf8_for_suffix(cafe, 5, 4, 2, &res, &err) == STRFENCE_STATUS_OK);
        assert(strfence_clamp_utf8_for_suffix_trusted(cafe, 5, 4, 2, &trusted) == STRFENCE_STATUS_OK);
        assert(same_clamp(&res, &trusted) && res.retained_len == 2 && res.was_truncated);

        const uint8_t crab[] = "Go\xF0\x9F\xA6\x80!";
        assert(strfence_floor_char_boundary_trusted(crab, 7, 4, &boundary) == STRFENCE_STATUS_OK && boundary == 2);
        assert(strfence_floor_char_boundary_trusted(crab, 7, 5, &boundary) == STRFENCE_STATUS_OK && boundary == 2);
        assert(strfence_floor_char_boundary_trusted(crab, 7, 6, &boundary) == STRFENCE_STATUS_OK && boundary == 6);
        assert(strfence_floor_char_boundary_trusted(crab, 7, 99, &boundary) == STRFENCE_STATUS_OK && boundary == 7);
        assert(strfence_floor_char_boundary(crab, 7, 4, &boundary, &err) == STRFENCE_STATUS_OK && boundary == 2);
        assert(strfence_truncate_utf8(crab, 7, 4, &res, &err) == STRFENCE_STATUS_OK);
        assert(strfence_truncate_utf8_trusted(crab, 7, 4, &trusted) == STRFENCE_STATUS_OK);
        assert(same_clamp(&res, &trusted) && res.retained_len == 2);
        assert(strfence_clamp_utf8_for_suffix(crab, 7, 6, 1, &res, &err) == STRFENCE_STATUS_OK);
        assert(strfence_clamp_utf8_for_suffix_trusted(crab, 7, 6, 1, &trusted) == STRFENCE_STATUS_OK);
        assert(same_clamp(&res, &trusted) && res.retained_len == 2);
        const uint8_t unicode_scalars[] = "a\xC3\xA9\xE2\x82\xAC\xF0\x9F\xA6\x80z";
        assert(strfence_clamp_chars(unicode_scalars, 11, 3, &res, &err) == STRFENCE_STATUS_OK);
        assert(strfence_clamp_chars_trusted(unicode_scalars, 11, 3, &trusted) == STRFENCE_STATUS_OK);
        assert(same_clamp(&res, &trusted) && res.retained_len == 6);
        assert(strfence_clamp_chars_for_suffix(unicode_scalars, 11, 4, 3, &res, &err) == STRFENCE_STATUS_OK);
        assert(strfence_clamp_chars_for_suffix_trusted(unicode_scalars, 11, 4, 3, &trusted) == STRFENCE_STATUS_OK);
        assert(same_clamp(&res, &trusted) && res.retained_len == 1);
        assert(strfence_clamp_chars_for_suffix(unicode_scalars, 11, 5, 3, &res, &err) == STRFENCE_STATUS_OK);
        assert(strfence_clamp_chars_for_suffix_trusted(unicode_scalars, 11, 5, 3, &trusted) == STRFENCE_STATUS_OK);
        assert(same_clamp(&res, &trusted) && !res.was_truncated);

        /* An interior NUL ends the answer, so a malformed byte after it no longer matters. */
        const uint8_t nul_in[] = "abc\0tail";
        assert(strfence_cstr_clamp_until_nul(nul_in, sizeof(nul_in) - 1, 16, &res, &err) == STRFENCE_STATUS_OK);
        assert(strfence_cstr_clamp_until_nul_trusted(nul_in, sizeof(nul_in) - 1, 16, &trusted) == STRFENCE_STATUS_OK);
        assert(same_clamp(&res, &trusted) && res.retained_len == 3 && res.was_truncated);
        const uint8_t nul_then_bad[] = { 'a', 'b', 'c', 0, 'x', 0xFF };
        assert(strfence_cstr_clamp_until_nul_trusted(nul_then_bad, sizeof(nul_then_bad), 16, &trusted) ==
               STRFENCE_STATUS_OK);
        assert(trusted.retained_len == 3 && trusted.original_len == sizeof(nul_then_bad) && trusted.was_truncated);
        assert(strfence_cstr_clamp_until_nul(nul_then_bad, sizeof(nul_then_bad), 16, &res, &err) ==
               STRFENCE_STATUS_INVALID_UTF8);
        assert(err.valid_up_to == 5);

        /* Garbage stays in bounds, and the pointer and length contracts are unchanged. */
        memset(trusted_filler, 0x80, sizeof(trusted_filler));
        assert(strfence_floor_char_boundary_trusted(trusted_filler, 32, 10, &boundary) == STRFENCE_STATUS_OK);
        assert(boundary <= 10);
        assert(strfence_floor_char_boundary_trusted(trusted_filler, 32, 99, &boundary) == STRFENCE_STATUS_OK && boundary == 32);
        assert(strfence_truncate_utf8_trusted(trusted_filler, 32, 0, &trusted) == STRFENCE_STATUS_OK);
        assert(trusted.retained_len == 0 && trusted.dropped_bytes == 32 && trusted.was_truncated);
        assert(strfence_truncate_utf8_trusted(NULL, 0, 4, &trusted) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_clamp_utf8_for_suffix_trusted(NULL, 0, 4, 1, &trusted) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_floor_char_boundary_trusted(NULL, 0, 0, &boundary) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_clamp_chars_trusted(NULL, 0, 4, &trusted) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_clamp_chars_for_suffix_trusted(NULL, 0, 4, 1, &trusted) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_cstr_clamp_until_nul_trusted(NULL, 0, 4, &trusted) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_cstr_clamp_until_nul_trusted(trusted_filler, 32, 4, NULL) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_truncate_utf8_trusted(trusted_filler, SIZE_MAX, 4, &trusted) == STRFENCE_STATUS_LENGTH_OVERFLOW);
        assert(strfence_cstr_clamp_until_nul_trusted(trusted_filler, SIZE_MAX, 4, &trusted) == STRFENCE_STATUS_LENGTH_OVERFLOW);
    }

    /* Per-scalar hygiene predicates and control tables: one code point in, no scratch encoding */
    {
        const uint32_t bidi_expected[12] = {
            0x061C, 0x200E, 0x200F, 0x202A, 0x202B, 0x202C, 0x202D, 0x202E, 0x2066, 0x2067, 0x2068, 0x2069
        };
        uint32_t bidi[12];
        uint32_t head[4];
        uint32_t seps[2];
        size_t len = 0;
        size_t i;
        bool flag = false;

        assert(strfence_hygiene_bidi_controls(bidi, 12, &len) == STRFENCE_STATUS_OK && len == 12);
        assert(memcmp(bidi, bidi_expected, sizeof(bidi)) == 0);
        for (i = 0; i < 12; i++) {
            assert(strfence_hygiene_is_bidi_control(bidi[i], &flag) == STRFENCE_STATUS_OK && flag);
            assert(strfence_hygiene_is_unsafe_display_control(bidi[i], &flag) == STRFENCE_STATUS_OK && flag);
            assert(strfence_hygiene_is_line_separator_control(bidi[i], &flag) == STRFENCE_STATUS_OK && !flag);
        }
        assert(strfence_hygiene_line_separator_controls(seps, 2, &len) == STRFENCE_STATUS_OK);
        assert(len == 2 && seps[0] == 0x2028 && seps[1] == 0x2029);
        for (i = 0; i < 2; i++) {
            assert(strfence_hygiene_is_line_separator_control(seps[i], &flag) == STRFENCE_STATUS_OK && flag);
            assert(strfence_hygiene_is_bidi_control(seps[i], &flag) == STRFENCE_STATUS_OK && !flag);
            assert(strfence_hygiene_is_unsafe_display_control(seps[i], &flag) == STRFENCE_STATUS_OK && !flag);
        }
        /* Plain text is clean, and the whitespace controls stay displayable. */
        assert(strfence_hygiene_is_bidi_control('a', &flag) == STRFENCE_STATUS_OK && !flag);
        assert(strfence_hygiene_is_bidi_control('\n', &flag) == STRFENCE_STATUS_OK && !flag);
        assert(strfence_hygiene_is_bidi_control('\r', &flag) == STRFENCE_STATUS_OK && !flag);
        assert(strfence_hygiene_is_line_separator_control('\n', &flag) == STRFENCE_STATUS_OK && !flag);
        assert(strfence_hygiene_is_line_separator_control('\r', &flag) == STRFENCE_STATUS_OK && !flag);
        assert(strfence_hygiene_is_unsafe_display_control('\t', &flag) == STRFENCE_STATUS_OK && !flag);
        assert(strfence_hygiene_is_unsafe_display_control('\n', &flag) == STRFENCE_STATUS_OK && !flag);
        assert(strfence_hygiene_is_unsafe_display_control('\r', &flag) == STRFENCE_STATUS_OK && !flag);
        assert(strfence_hygiene_is_unsafe_display_control(0x202E, &flag) == STRFENCE_STATUS_OK && flag);
        assert(strfence_hygiene_is_unsafe_display_control(0x1B, &flag) == STRFENCE_STATUS_OK && flag);
        /* A non-scalar code point is rejected fail-closed instead of reported as clean. */
        assert(strfence_hygiene_is_bidi_control(0xD800, &flag) == STRFENCE_STATUS_INVALID_ARGUMENT);
        assert(strfence_hygiene_is_unsafe_display_control(0xDFFF, &flag) == STRFENCE_STATUS_INVALID_ARGUMENT);
        assert(strfence_hygiene_is_line_separator_control(0x110000u, &flag) == STRFENCE_STATUS_INVALID_ARGUMENT);
        assert(strfence_hygiene_is_bidi_control('a', NULL) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_hygiene_is_unsafe_display_control('a', NULL) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_hygiene_is_line_separator_control('a', NULL) == STRFENCE_STATUS_NULL_POINTER);
        /* A zero capacity with a NULL `out` is a length query; a larger cap is a truncated copy. */
        assert(strfence_hygiene_bidi_controls(NULL, 0, &len) == STRFENCE_STATUS_OK && len == 12);
        assert(strfence_hygiene_line_separator_controls(NULL, 0, &len) == STRFENCE_STATUS_OK && len == 2);
        memset(head, 0xFF, sizeof(head));
        assert(strfence_hygiene_bidi_controls(head, 4, &len) == STRFENCE_STATUS_OK && len == 12);
        assert(memcmp(head, bidi_expected, 4 * sizeof(uint32_t)) == 0);
        assert(strfence_hygiene_bidi_controls(NULL, 4, &len) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_hygiene_line_separator_controls(NULL, 1, &len) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_hygiene_bidi_controls(bidi, 12, NULL) == STRFENCE_STATUS_NULL_POINTER);
    }

    /* In-place handles: caller storage + caller buffers, no heap allocation */
    {
        assert(strfence_utf8_validator_sizeof() <= STRFENCE_UTF8_VALIDATOR_SIZE);
        assert(strfence_utf8_validator_alignof() <= STRFENCE_UTF8_VALIDATOR_ALIGN);
        STRFENCE_UTF8_VALIDATOR_STORAGE(vstore);
        StrfenceUtf8Validator *val = (StrfenceUtf8Validator *)vstore;
        assert(strfence_utf8_validator_init(NULL) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_utf8_validator_init(val) == STRFENCE_STATUS_OK);
        uint64_t total = 0;
        StrfenceStreamUtf8Error serr;
        assert(strfence_utf8_validator_push(val, (const uint8_t *)"ok\xF0\x9F\xA6\x80", 6, &serr) == STRFENCE_STATUS_OK);
        assert(strfence_utf8_validator_finish(val, &total, &serr) == STRFENCE_STATUS_OK);
        assert(total == 6);
        strfence_utf8_validator_deinit(val);
        strfence_utf8_validator_deinit(NULL);

        assert(strfence_stream_clamper_sizeof() <= STRFENCE_STREAM_CLAMPER_SIZE);
        assert(strfence_stream_clamper_alignof() <= STRFENCE_STREAM_CLAMPER_ALIGN);
        uint8_t prefix[4];
        STRFENCE_STREAM_CLAMPER_STORAGE(cstore);
        StrfenceStreamClamper *cl = (StrfenceStreamClamper *)cstore;
        assert(strfence_stream_clamper_init(cl, NULL, 3) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_stream_clamper_init(cl, prefix, SIZE_MAX) == STRFENCE_STATUS_LENGTH_OVERFLOW);
        assert(strfence_stream_clamper_init(cl, prefix, 3) == STRFENCE_STATUS_OK);
        size_t cap = 0;
        assert(strfence_stream_clamper_max_bytes(cl, &cap) == STRFENCE_STATUS_OK);
        assert(cap == 3);
        assert(strfence_stream_clamper_push(cl, (const uint8_t *)"caf\xC3\xA9", 5, &serr) == STRFENCE_STATUS_OK);
        StrfenceStreamClampResult sres;
        assert(strfence_stream_clamper_finish(cl, &sres, &serr) == STRFENCE_STATUS_OK);
        assert(sres.retained_len == 3 && sres.original_len == 5 && memcmp(prefix, "caf", 3) == 0);
        const uint8_t *dptr = NULL;
        size_t dlen = 0;
        assert(strfence_stream_clamper_data(cl, &dptr, &dlen) == STRFENCE_STATUS_OK);
        assert(dptr == prefix && dlen == 3);
        strfence_stream_clamper_deinit(cl);
        strfence_stream_clamper_deinit(NULL);

        STRFENCE_STREAM_CLAMPER_STORAGE(hstore);
        StrfenceStreamClamper *hc = (StrfenceStreamClamper *)hstore;
        assert(strfence_stream_clamper_init_alloc(NULL, 4) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_stream_clamper_init_alloc(hc, SIZE_MAX) == STRFENCE_STATUS_LENGTH_OVERFLOW);
        assert(strfence_stream_clamper_init_alloc(hc, 4) == STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_push(hc, (const uint8_t *)"ok", 2, &serr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_finish(hc, &sres, &serr) == STRFENCE_STATUS_OK);
        assert(sres.retained_len == 2);
        strfence_stream_clamper_deinit(hc);

        /* Truncation suffix: a whole stream gains none, an overflowing one is backed off for it. */
        StrfenceUtf8Error suffix_err;
        uint8_t sbuf[6];
        assert(strfence_stream_clamper_init_with_suffix(cl, sbuf, sizeof(sbuf), (const uint8_t *)"..", 2, &suffix_err) ==
               STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_push(cl, (const uint8_t *)"abcdef", 6, &serr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_finish(cl, &sres, &serr) == STRFENCE_STATUS_OK);
        assert(sres.retained_len == 6 && sres.retained_prefix_bytes == 6 && !sres.was_truncated && !sres.suffix_applied);
        strfence_stream_clamper_deinit(cl);
        assert(strfence_stream_clamper_init_with_suffix(cl, sbuf, sizeof(sbuf), (const uint8_t *)"..", 2, &suffix_err) ==
               STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_push(cl, (const uint8_t *)"abcdefg", 7, &serr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_finish(cl, &sres, &serr) == STRFENCE_STATUS_OK);
        assert(sres.retained_len == 6 && sres.retained_prefix_bytes == 4 && sres.dropped_bytes == 3 && sres.suffix_applied);
        assert(memcmp(sbuf, "abcd..", 6) == 0);
        strfence_stream_clamper_deinit(cl);
        assert(strfence_stream_clamper_init_with_suffix(cl, sbuf, sizeof(sbuf), sbuf + 5, 1, &suffix_err) ==
               STRFENCE_STATUS_INVALID_ARGUMENT);
        assert(strfence_stream_clamper_init_alloc_with_suffix(hc, 3, (const uint8_t *)"..", 2, &suffix_err) ==
               STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_push(hc, (const uint8_t *)"abcd", 4, &serr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_finish(hc, &sres, &serr) == STRFENCE_STATUS_OK);
        assert(sres.retained_len == 3 && sres.retained_prefix_bytes == 1 && sres.suffix_applied);
        strfence_stream_clamper_deinit(hc);

        /* A chunk inside the borrowed buffer is refused and leaves the handle usable. */
        uint8_t lent[12];
        memcpy(lent, "########ijkl", sizeof(lent));
        assert(strfence_stream_clamper_init(cl, lent, 8) == STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_push(cl, (const uint8_t *)"XYZ", 3, &serr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_push(cl, lent + 2, 10, &serr) == STRFENCE_STATUS_INVALID_ARGUMENT);
        assert(strfence_stream_clamper_push(cl, lent + 8, 4, &serr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_clamper_finish(cl, &sres, &serr) == STRFENCE_STATUS_OK);
        assert(sres.retained_len == 7 && memcmp(lent, "XYZijkl", 7) == 0);
        strfence_stream_clamper_deinit(cl);

        /* The heap constructor reports which of its two NULL causes occurred. */
        StrfenceStatus cst = STRFENCE_STATUS_INTERNAL_ERROR;
        assert(strfence_stream_clamper_new_with_status(SIZE_MAX, &cst) == NULL);
        assert(cst == STRFENCE_STATUS_LENGTH_OVERFLOW);
        StrfenceStreamClamper *hnew = strfence_stream_clamper_new_with_status(4, &cst);
        assert(hnew != NULL && cst == STRFENCE_STATUS_OK);
        strfence_stream_clamper_free(hnew);

        assert(strfence_stream_chunker_sizeof() <= STRFENCE_STREAM_CHUNKER_SIZE);
        assert(strfence_stream_chunker_alignof() <= STRFENCE_STREAM_CHUNKER_ALIGN);
        uint8_t chunk_buf[4];
        STRFENCE_STREAM_CHUNKER_STORAGE(kstore);
        StrfenceStreamChunker *ck = (StrfenceStreamChunker *)kstore;
        StrfenceStreamChunkError scerr;
        assert(strfence_stream_chunker_init(ck, chunk_buf, 3, &scerr) == STRFENCE_STATUS_BUFFER_TOO_SMALL);
        assert(scerr.provided_bytes == 3);
        assert(strfence_stream_chunker_init(NULL, chunk_buf, 4, &scerr) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_stream_chunker_init(ck, chunk_buf, sizeof(chunk_buf), &scerr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_chunker_max_bytes(ck, &cap) == STRFENCE_STATUS_OK && cap == sizeof(chunk_buf));
        assert(strfence_stream_chunker_max_bytes(NULL, &cap) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_stream_chunker_max_bytes(ck, NULL) == STRFENCE_STATUS_NULL_POINTER);
        ChunkCollect acc;
        memset(&acc, 0, sizeof(acc));
        assert(strfence_stream_chunker_push(ck, (const uint8_t *)"caf\xC3\xA9!", 6, on_chunk, &acc, &scerr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_chunker_finish(ck, on_chunk, &acc, &scerr) == STRFENCE_STATUS_OK);
        assert(acc.count == 2 && acc.len == 6 && memcmp(acc.buf, "caf\xC3\xA9!", 6) == 0);
        strfence_stream_chunker_deinit(ck);

        memcpy(lent, "########hijk", sizeof(lent));
        memset(&acc, 0, sizeof(acc));
        assert(strfence_stream_chunker_init(ck, lent, 8, &scerr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_chunker_push(ck, (const uint8_t *)"XYZdefg", 7, on_chunk, &acc, &scerr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_chunker_push(ck, lent + 2, 10, on_chunk, &acc, &scerr) == STRFENCE_STATUS_INVALID_ARGUMENT);
        assert(acc.count == 0);
        assert(strfence_stream_chunker_push(ck, lent + 8, 4, on_chunk, &acc, &scerr) == STRFENCE_STATUS_OK);
        assert(strfence_stream_chunker_finish(ck, on_chunk, &acc, &scerr) == STRFENCE_STATUS_OK);
        assert(acc.len == 11 && memcmp(acc.buf, "XYZdefghijk", 11) == 0);
        strfence_stream_chunker_deinit(ck);

        StrfenceStatus st = STRFENCE_STATUS_INTERNAL_ERROR;
        STRFENCE_STREAM_CHUNKER_STORAGE(hkstore);
        StrfenceStreamChunker *hk = (StrfenceStreamChunker *)hkstore;
        assert(strfence_stream_chunker_init_alloc(hk, 2, &st, &scerr) == STRFENCE_STATUS_BUFFER_TOO_SMALL);
        assert(st == STRFENCE_STATUS_BUFFER_TOO_SMALL && scerr.provided_bytes == 2);
        assert(strfence_stream_chunker_init_alloc(hk, SIZE_MAX, &st, &scerr) == STRFENCE_STATUS_LENGTH_OVERFLOW);
        assert(strfence_stream_chunker_init_alloc(hk, 4, &st, &scerr) == STRFENCE_STATUS_OK && st == STRFENCE_STATUS_OK);
        assert(strfence_stream_chunker_max_bytes(hk, &cap) == STRFENCE_STATUS_OK && cap == 4);
        memset(&acc, 0, sizeof(acc));
        assert(strfence_stream_chunker_push(hk, (const uint8_t *)"abcd", 4, on_chunk, &acc, &scerr) == STRFENCE_STATUS_OK);
        assert(acc.count == 1 && acc.len == 4);
        strfence_stream_chunker_deinit(hk);
    }

    /* In-place streaming encoded writers (no heap allocation) */
    {
        StrfenceUtf8Error err;
        size_t n = 0;
        bool b = false;
        assert(strfence_json_writer_sizeof() <= STRFENCE_WRITER_SIZE);
        assert(strfence_json_writer_alignof() <= STRFENCE_WRITER_ALIGN);
        assert(strfence_url_writer_sizeof() <= STRFENCE_WRITER_SIZE);
        assert(strfence_url_writer_alignof() <= STRFENCE_WRITER_ALIGN);
        assert(strfence_xml_writer_sizeof() <= STRFENCE_WRITER_SIZE);
        assert(strfence_xml_writer_alignof() <= STRFENCE_WRITER_ALIGN);
        assert(strfence_cstr_writer_sizeof() <= STRFENCE_WRITER_SIZE);
        assert(strfence_cstr_writer_alignof() <= STRFENCE_WRITER_ALIGN);
        assert(strfence_bounded_writer_sizeof() <= STRFENCE_WRITER_SIZE);
        assert(strfence_bounded_writer_alignof() <= STRFENCE_WRITER_ALIGN);

        uint8_t dst[8];
        STRFENCE_WRITER_STORAGE(jstore);
        StrfenceJsonWriter *jw = (StrfenceJsonWriter *)jstore;
        assert(strfence_json_writer_init(NULL, dst, sizeof(dst)) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_json_writer_init(jw, NULL, sizeof(dst)) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_json_writer_init(jw, dst, sizeof(dst)) == STRFENCE_STATUS_OK);
        assert(strfence_json_writer_capacity(jw, &n) == STRFENCE_STATUS_OK && n == sizeof(dst));
        assert(strfence_json_writer_write(jw, (const uint8_t *)"a\"b", 3, &err) == STRFENCE_STATUS_OK);
        assert(strfence_json_writer_written_bytes(jw, &n) == STRFENCE_STATUS_OK && n == 4);
        assert(strfence_json_writer_retained_raw_bytes(jw, &n) == STRFENCE_STATUS_OK && n == 3);
        const uint8_t bad[] = { 'x', 0xFF };
        assert(strfence_json_writer_write(jw, bad, 2, &err) == STRFENCE_STATUS_INVALID_UTF8);
        assert(err.valid_up_to == 1);
        assert(strfence_json_writer_written_bytes(jw, &n) == STRFENCE_STATUS_OK && n == 4);
        assert(strfence_json_writer_write(jw, (const uint8_t *)"\xF0\x9F\xA6\x80", 4, &err) == STRFENCE_STATUS_OK);
        assert(strfence_json_writer_write(jw, (const uint8_t *)"c", 1, &err) == STRFENCE_STATUS_OK);
        assert(strfence_json_writer_was_truncated(jw, &b) == STRFENCE_STATUS_OK && b);
        assert(strfence_json_writer_original_len(jw, &n) == STRFENCE_STATUS_OK && n == 8);
        StrfenceEncodedWriteResult jr;
        assert(strfence_json_writer_finish(jw, &jr) == STRFENCE_STATUS_OK);
        assert(jr.written_bytes == 8 && jr.retained_raw_bytes == 7 && jr.original_len == 8 && jr.dropped_bytes == 1 && jr.was_truncated);
        assert(memcmp(dst, "a\\\"b\xF0\x9F\xA6\x80", 8) == 0);
        assert(!jr.suffix_applied);

        /* A finished writer whose storage is untouched refuses every call and leaves `dst` alone. */
        memset(dst, '#', sizeof(dst));
        assert(strfence_json_writer_write(jw, (const uint8_t *)"x", 1, &err) == STRFENCE_STATUS_STREAM_FINISHED);
        assert(strfence_json_writer_finish(jw, &jr) == STRFENCE_STATUS_STREAM_FINISHED);
        assert(strfence_json_writer_written_bytes(jw, &n) == STRFENCE_STATUS_STREAM_FINISHED);
        assert(memcmp(dst, "########", 8) == 0);

        /* The suffix is copied verbatim once the escaped output overflows `dst`. */
        assert(strfence_json_writer_init_with_suffix(jw, dst, sizeof(dst), (const uint8_t *)"...", 3, &err) ==
               STRFENCE_STATUS_OK);
        assert(strfence_json_writer_write(jw, (const uint8_t *)"a\"bcdefg", 8, &err) == STRFENCE_STATUS_OK);
        assert(strfence_json_writer_finish(jw, &jr) == STRFENCE_STATUS_OK);
        assert(jr.written_bytes == 8 && jr.retained_raw_bytes == 4 && jr.original_len == 8 && jr.dropped_bytes == 4);
        assert(jr.was_truncated && jr.suffix_applied);
        assert(memcmp(dst, "a\\\"bc...", 8) == 0);
        assert(strfence_json_writer_init_with_suffix(jw, dst, sizeof(dst), dst + 7, 1, &err) ==
               STRFENCE_STATUS_INVALID_ARGUMENT);

        /* Input inside `dst` is refused like the overlap of a one-shot write. */
        assert(strfence_json_writer_init(jw, dst, sizeof(dst)) == STRFENCE_STATUS_OK);
        assert(strfence_json_writer_write(jw, dst, 4, &err) == STRFENCE_STATUS_INVALID_ARGUMENT);
        assert(strfence_json_writer_write(jw, (const uint8_t *)"ok", 2, &err) == STRFENCE_STATUS_OK);
        assert(strfence_json_writer_finish(jw, &jr) == STRFENCE_STATUS_OK);
        assert(jr.written_bytes == 2 && memcmp(dst, "ok", 2) == 0);

        uint8_t udst[6];
        STRFENCE_WRITER_STORAGE(ustore);
        StrfenceUrlWriter *uw = (StrfenceUrlWriter *)ustore;
        assert(strfence_url_writer_init(uw, udst, sizeof(udst)) == STRFENCE_STATUS_OK);
        assert(strfence_url_writer_capacity(uw, &n) == STRFENCE_STATUS_OK && n == sizeof(udst));
        assert(strfence_url_writer_write(uw, (const uint8_t *)"a \xC3\xA9", 4, &err) == STRFENCE_STATUS_OK);
        /* The accessors report the state that finish confirms. */
        assert(strfence_url_writer_written_bytes(uw, &n) == STRFENCE_STATUS_OK && n == 4);
        assert(strfence_url_writer_retained_raw_bytes(uw, &n) == STRFENCE_STATUS_OK && n == 2);
        assert(strfence_url_writer_original_len(uw, &n) == STRFENCE_STATUS_OK && n == 4);
        assert(strfence_url_writer_was_truncated(uw, &b) == STRFENCE_STATUS_OK && b);
        StrfenceEncodedWriteResult ur;
        assert(strfence_url_writer_finish(uw, &ur) == STRFENCE_STATUS_OK);
        assert(ur.written_bytes == 4 && ur.retained_raw_bytes == 2 && ur.original_len == 4 && ur.was_truncated);
        assert(memcmp(udst, "a%20", 4) == 0);
        uint8_t usdst[12];
        assert(strfence_url_writer_init_with_suffix(uw, usdst, sizeof(usdst), (const uint8_t *)"%E2%80%A6", 9, &err) ==
               STRFENCE_STATUS_OK);
        assert(strfence_url_writer_write(uw, (const uint8_t *)"a b c d e f", 11, &err) == STRFENCE_STATUS_OK);
        assert(strfence_url_writer_finish(uw, &ur) == STRFENCE_STATUS_OK);
        /* The `%20` after "a" would end past the 3 bytes left beside the suffix. */
        assert(ur.written_bytes == 10 && ur.retained_raw_bytes == 1 && ur.dropped_bytes == 10 && ur.suffix_applied);
        assert(memcmp(usdst, "a%E2%80%A6", 10) == 0);

        uint8_t xdst[8];
        STRFENCE_WRITER_STORAGE(xstore);
        StrfenceXmlWriter *xw = (StrfenceXmlWriter *)xstore;
        assert(strfence_xml_writer_init(xw, xdst, sizeof(xdst)) == STRFENCE_STATUS_OK);
        assert(strfence_xml_writer_capacity(xw, &n) == STRFENCE_STATUS_OK && n == sizeof(xdst));
        assert(strfence_xml_writer_write(xw, (const uint8_t *)"a&\xF0\x9F\xA6\x80", 6, &err) == STRFENCE_STATUS_OK);
        assert(strfence_xml_writer_written_bytes(xw, &n) == STRFENCE_STATUS_OK && n == 6);
        assert(strfence_xml_writer_retained_raw_bytes(xw, &n) == STRFENCE_STATUS_OK && n == 2);
        assert(strfence_xml_writer_original_len(xw, &n) == STRFENCE_STATUS_OK && n == 6);
        assert(strfence_xml_writer_was_truncated(xw, &b) == STRFENCE_STATUS_OK && b);
        StrfenceEncodedWriteResult xr;
        assert(strfence_xml_writer_finish(xw, &xr) == STRFENCE_STATUS_OK);
        assert(xr.written_bytes == 6 && xr.retained_raw_bytes == 2 && xr.original_len == 6 && xr.dropped_bytes == 4 && xr.was_truncated);
        assert(memcmp(xdst, "a&amp;", 6) == 0);
        /* A suffix longer than `dst` leaves the output empty and is omitted. */
        assert(strfence_xml_writer_init_with_suffix(xw, xdst, 2, (const uint8_t *)"...", 3, &err) == STRFENCE_STATUS_OK);
        assert(strfence_xml_writer_write(xw, (const uint8_t *)"abc", 3, &err) == STRFENCE_STATUS_OK);
        assert(strfence_xml_writer_finish(xw, &xr) == STRFENCE_STATUS_OK);
        assert(xr.written_bytes == 0 && xr.retained_raw_bytes == 0 && xr.was_truncated && !xr.suffix_applied);
        assert(strfence_xml_writer_init_with_suffix(xw, xdst, sizeof(xdst), (const uint8_t *)"..", 2, &err) ==
               STRFENCE_STATUS_OK);
        assert(strfence_xml_writer_write(xw, (const uint8_t *)"a&bcd", 5, &err) == STRFENCE_STATUS_OK);
        assert(strfence_xml_writer_finish(xw, &xr) == STRFENCE_STATUS_OK);
        assert(xr.written_bytes == 8 && xr.retained_raw_bytes == 2 && xr.dropped_bytes == 3 && xr.suffix_applied);
        assert(memcmp(xdst, "a&amp;..", 8) == 0);

        uint8_t cdst[6];
        STRFENCE_WRITER_STORAGE(cstore);
        StrfenceCStrWriter *cw = (StrfenceCStrWriter *)cstore;
        assert(strfence_cstr_writer_init(cw, cdst, sizeof(cdst), true) == STRFENCE_STATUS_OK);
        /* The total capacity keeps the reserved `\0`; the payload capacity is one byte less. */
        assert(strfence_cstr_writer_capacity(cw, &n) == STRFENCE_STATUS_OK && n == sizeof(cdst));
        assert(strfence_cstr_writer_payload_capacity(cw, &n) == STRFENCE_STATUS_OK && n == 5);
        assert(strfence_cstr_writer_write(cw, (const uint8_t *)"a\0", 2, &err) == STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_write(cw, (const uint8_t *)"bc", 2, &err) == STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_written_bytes(cw, &n) == STRFENCE_STATUS_OK && n == 5);
        assert(strfence_cstr_writer_retained_raw_bytes(cw, &n) == STRFENCE_STATUS_OK && n == 3);
        assert(strfence_cstr_writer_original_len(cw, &n) == STRFENCE_STATUS_OK && n == 4);
        assert(strfence_cstr_writer_was_truncated(cw, &b) == STRFENCE_STATUS_OK && b);
        assert(strfence_cstr_writer_had_nul(cw, &b) == STRFENCE_STATUS_OK && b);
        StrfenceBoundedCStrResult cr;
        assert(strfence_cstr_writer_finish(cw, &cr) == STRFENCE_STATUS_OK);
        assert(cr.written_bytes == 5 && cr.retained_raw_bytes == 3 && cr.original_len == 4 && cr.dropped_bytes == 1);
        assert(cr.nul_terminated && cr.had_nul && cr.was_truncated);
        assert(memcmp(cdst, "a\xEF\xBF\xBD" "b\0", 6) == 0);

        assert(strfence_cstr_writer_init(cw, cdst, sizeof(cdst), false) == STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_capacity(cw, &n) == STRFENCE_STATUS_OK && n == sizeof(cdst));
        assert(strfence_cstr_writer_write(cw, (const uint8_t *)"ab\0cd", 5, &err) == STRFENCE_STATUS_OK);
        /* Under the until-NUL policy an interior `\0` stops the payload and counts as truncation,
         * like a capacity stop. */
        assert(strfence_cstr_writer_written_bytes(cw, &n) == STRFENCE_STATUS_OK && n == 2);
        assert(strfence_cstr_writer_retained_raw_bytes(cw, &n) == STRFENCE_STATUS_OK && n == 2);
        assert(strfence_cstr_writer_original_len(cw, &n) == STRFENCE_STATUS_OK && n == 5);
        assert(strfence_cstr_writer_was_truncated(cw, &b) == STRFENCE_STATUS_OK && b);
        assert(strfence_cstr_writer_finish(cw, &cr) == STRFENCE_STATUS_OK);
        assert(cr.written_bytes == 2 && cr.retained_raw_bytes == 2 && cr.original_len == 5 && cr.was_truncated && cr.had_nul);
        assert(memcmp(cdst, "ab\0", 3) == 0);

        /* Under the sanitized policy an interior `\0` that fits is replaced with U+FFFD, not
         * truncated: only `had_nul` reports it, so `was_truncated` stays false before and after
         * finish. */
        uint8_t ndst[8];
        assert(strfence_cstr_writer_init(cw, ndst, sizeof(ndst), true) == STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_write(cw, (const uint8_t *)"a\0b", 3, &err) == STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_written_bytes(cw, &n) == STRFENCE_STATUS_OK && n == 5);
        assert(strfence_cstr_writer_retained_raw_bytes(cw, &n) == STRFENCE_STATUS_OK && n == 3);
        assert(strfence_cstr_writer_original_len(cw, &n) == STRFENCE_STATUS_OK && n == 3);
        assert(strfence_cstr_writer_was_truncated(cw, &b) == STRFENCE_STATUS_OK && !b);
        assert(strfence_cstr_writer_had_nul(cw, &b) == STRFENCE_STATUS_OK && b);
        assert(strfence_cstr_writer_finish(cw, &cr) == STRFENCE_STATUS_OK);
        assert(cr.written_bytes == 5 && cr.retained_raw_bytes == 3 && cr.original_len == 3 && cr.dropped_bytes == 0);
        assert(!cr.was_truncated && cr.had_nul && cr.nul_terminated && !cr.suffix_applied);
        assert(memcmp(ndst, "a\xEF\xBF\xBD" "b\0", 6) == 0);

        /* The suffix-carrying writer appends "..." only after a capacity truncation. */
        uint8_t sdst[8];
        assert(strfence_cstr_writer_init_with_suffix(cw, sdst, sizeof(sdst), false, (const uint8_t *)"...", 3, &err) ==
               STRFENCE_STATUS_OK);
        /* The suffix is not reserved up front: the payload capacity is still dst_len - 1. */
        assert(strfence_cstr_writer_payload_capacity(cw, &n) == STRFENCE_STATUS_OK && n == 7);
        assert(strfence_cstr_writer_write(cw, (const uint8_t *)"ab\0cd", 5, &err) == STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_finish(cw, &cr) == STRFENCE_STATUS_OK);
        assert(cr.written_bytes == 2 && cr.had_nul && !cr.suffix_applied);
        assert(memcmp(sdst, "ab\0", 3) == 0);

        assert(strfence_cstr_writer_init_with_suffix(cw, sdst, sizeof(sdst), false, (const uint8_t *)"...", 3, &err) ==
               STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_write(cw, (const uint8_t *)"abcde", 5, &err) == STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_write(cw, (const uint8_t *)"fg", 2, &err) == STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_written_bytes(cw, &n) == STRFENCE_STATUS_OK && n == 7);
        assert(strfence_cstr_writer_write(cw, (const uint8_t *)"h", 1, &err) == STRFENCE_STATUS_OK);
        /* Room for "..." is carved out only now: the payload backs off to "abcd". */
        assert(strfence_cstr_writer_written_bytes(cw, &n) == STRFENCE_STATUS_OK && n == 4);
        assert(strfence_cstr_writer_finish(cw, &cr) == STRFENCE_STATUS_OK);
        assert(cr.written_bytes == 7 && cr.retained_raw_bytes == 4 && cr.original_len == 8 && cr.dropped_bytes == 4);
        assert(cr.was_truncated && cr.nul_terminated && !cr.had_nul && cr.suffix_applied);
        assert(memcmp(sdst, "abcd...\0", 8) == 0);

        /* A suffix longer than the payload capacity leaves an empty prefix and is omitted. */
        assert(strfence_cstr_writer_init_with_suffix(cw, sdst, 5, false, (const uint8_t *)".....", 5, &err) ==
               STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_write(cw, (const uint8_t *)"abcdef", 6, &err) == STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_finish(cw, &cr) == STRFENCE_STATUS_OK);
        assert(sdst[0] == 0 && cr.written_bytes == 0 && cr.retained_raw_bytes == 0 && !cr.suffix_applied && cr.nul_terminated);

        /* The sanitized policy never splits a U+FFFD: "a\0\0b" into 8 -> 'a' + U+FFFD + "..." + '\0'. */
        assert(strfence_cstr_writer_init_with_suffix(cw, sdst, sizeof(sdst), true, (const uint8_t *)"...", 3, &err) ==
               STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_write(cw, (const uint8_t *)"a\0\0b", 4, &err) == STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_finish(cw, &cr) == STRFENCE_STATUS_OK);
        assert(cr.written_bytes == 7 && cr.retained_raw_bytes == 2 && cr.had_nul && cr.suffix_applied);
        assert(memcmp(sdst, "a\xEF\xBF\xBD...\0", 8) == 0);

        /* `had_nul` describes the retained output: backing off for "..." drops the only U+FFFD. */
        assert(strfence_cstr_writer_init_with_suffix(cw, sdst, sizeof(sdst), true, (const uint8_t *)"...", 3, &err) ==
               STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_write(cw, (const uint8_t *)"abc\0", 4, &err) == STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_had_nul(cw, &b) == STRFENCE_STATUS_OK && b);
        assert(strfence_cstr_writer_write(cw, (const uint8_t *)"de", 2, &err) == STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_had_nul(cw, &b) == STRFENCE_STATUS_OK && !b);
        assert(strfence_cstr_writer_finish(cw, &cr) == STRFENCE_STATUS_OK);
        assert(cr.written_bytes == 6 && cr.retained_raw_bytes == 3 && !cr.had_nul && cr.suffix_applied);
        assert(memcmp(sdst, "abc...\0", 7) == 0);

        /* Suffix contracts: strict UTF-8, no `\0`, non-null even when empty. */
        assert(strfence_cstr_writer_init_with_suffix(cw, sdst, sizeof(sdst), false, (const uint8_t *)"\xFF", 1, &err) ==
               STRFENCE_STATUS_INVALID_UTF8);
        assert(strfence_cstr_writer_init_with_suffix(cw, sdst, sizeof(sdst), false, (const uint8_t *)".\0", 2, &err) ==
               STRFENCE_STATUS_INVALID_ARGUMENT);
        assert(strfence_cstr_writer_init_with_suffix(cw, sdst, sizeof(sdst), false, NULL, 0, &err) ==
               STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_cstr_writer_init_with_suffix(cw, sdst, sizeof(sdst), false, (const uint8_t *)"", 0, &err) ==
               STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_write(cw, (const uint8_t *)"ab\0cd", 5, &err) == STRFENCE_STATUS_OK);
        assert(strfence_cstr_writer_finish(cw, &cr) == STRFENCE_STATUS_OK);
        assert(cr.written_bytes == 2 && cr.had_nul && !cr.suffix_applied);

        uint8_t bdst[7];
        STRFENCE_WRITER_STORAGE(bstore);
        StrfenceBoundedWriter *bw = (StrfenceBoundedWriter *)bstore;
        assert(strfence_bounded_writer_init(bw, bdst, sizeof(bdst), (const uint8_t *)"...", 3, &err) == STRFENCE_STATUS_OK);
        assert(strfence_bounded_writer_capacity(bw, &n) == STRFENCE_STATUS_OK && n == sizeof(bdst));
        assert(strfence_bounded_writer_capacity(bw, NULL) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_bounded_writer_write(bw, (const uint8_t *)"caf\xC3\xA9", 5, &err) == STRFENCE_STATUS_OK);
        assert(strfence_bounded_writer_write(bw, (const uint8_t *)" world", 6, &err) == STRFENCE_STATUS_OK);
        assert(strfence_bounded_writer_original_len(bw, &n) == STRFENCE_STATUS_OK && n == 11);
        assert(strfence_bounded_writer_capacity(bw, &n) == STRFENCE_STATUS_OK && n == sizeof(bdst));
        assert(strfence_bounded_writer_was_truncated(bw, &b) == STRFENCE_STATUS_OK && b);
        StrfenceBoundedWriteResult br;
        assert(strfence_bounded_writer_finish(bw, &br) == STRFENCE_STATUS_OK);
        assert(br.written_bytes == 6 && br.retained_prefix_bytes == 3 && br.original_len == 11 && br.dropped_bytes == 8);
        assert(br.was_truncated && br.suffix_applied);
        assert(memcmp(bdst, "caf...", 6) == 0);

        /* An invalid suffix is rejected before the writer is initialized. */
        const uint8_t bad_suffix[] = { '.', 0xFF };
        assert(strfence_bounded_writer_init(bw, bdst, sizeof(bdst), bad_suffix, 2, &err) == STRFENCE_STATUS_INVALID_UTF8);
        assert(strfence_bounded_writer_init(bw, bdst, sizeof(bdst), (const uint8_t *)"", 0, &err) == STRFENCE_STATUS_OK);
        assert(strfence_bounded_writer_write(bw, (const uint8_t *)"hello", 5, &err) == STRFENCE_STATUS_OK);
        assert(strfence_bounded_writer_finish(bw, &br) == STRFENCE_STATUS_OK);
        assert(br.written_bytes == 5 && !br.suffix_applied && !br.was_truncated);
        assert(strfence_bounded_writer_finish(bw, &br) == STRFENCE_STATUS_STREAM_FINISHED);
        /* Neither the suffix nor later input may lie inside `dst`; a suffix right after it may.
         * A refused suffix is not read, so the contents of `dst` do not affect the status. */
        bdst[6] = 0xFF;
        assert(strfence_bounded_writer_init(bw, bdst, sizeof(bdst), bdst + 6, 1, &err) == STRFENCE_STATUS_INVALID_ARGUMENT);
        memcpy(bdst, "#####..", sizeof(bdst));
        assert(strfence_bounded_writer_init(bw, bdst, 5, bdst + 5, 2, &err) == STRFENCE_STATUS_OK);
        assert(strfence_bounded_writer_write(bw, bdst, 1, &err) == STRFENCE_STATUS_INVALID_ARGUMENT);
        assert(strfence_bounded_writer_write(bw, (const uint8_t *)"abcdef", 6, &err) == STRFENCE_STATUS_OK);
        assert(strfence_bounded_writer_finish(bw, &br) == STRFENCE_STATUS_OK);
        assert(br.written_bytes == 5 && br.suffix_applied && memcmp(bdst, "abc..", 5) == 0);
    }

    /* Markdown previews and chunks: a cut or split code block is closed and reopened */
    {
        const uint8_t *code = (const uint8_t *)"```\none\nthree\n```";
        const size_t code_len = strlen((const char *)code);
        StrfenceUtf8Error err;
        StrfenceMarkdownClampResult md;
        assert(strfence_markdown_clamp(code, code_len, code_len, &md, &err) == STRFENCE_STATUS_OK);
        assert(md.retained_len == code_len && md.rendered_len == code_len && !md.was_truncated && !md.closes_fence);
        assert(strfence_markdown_clamp_for_suffix(code, code_len, 15, 4, &md, &err) == STRFENCE_STATUS_OK);
        assert(md.retained_len == 7 && md.rendered_len == 11 && md.original_len == code_len && md.dropped_bytes == 10);
        assert(md.was_truncated && md.closes_fence);
        uint8_t dst[15];
        assert(strfence_markdown_write_into(dst, 11, code, code_len, &md, &err) == STRFENCE_STATUS_OK);
        assert(md.rendered_len == 11 && memcmp(dst, "```\none\n```", 11) == 0);
        /* The caller appends the suffix, which starts with a line break after a closing fence. */
        assert(strfence_markdown_write_into_for_suffix(dst, sizeof(dst), code, code_len, 4, &md, &err) == STRFENCE_STATUS_OK);
        assert(md.was_truncated && md.closes_fence && md.rendered_len + 4 == sizeof(dst));
        memcpy(dst + md.rendered_len, "\n...", 4);
        assert(memcmp(dst, "```\none\n```\n...", sizeof(dst)) == 0);

        assert(strfence_markdown_chunker_sizeof() <= STRFENCE_MARKDOWN_CHUNKER_SIZE);
        assert(strfence_markdown_chunker_alignof() <= STRFENCE_MARKDOWN_CHUNKER_ALIGN);
        STRFENCE_MARKDOWN_CHUNKER_STORAGE(mstore);
        StrfenceMarkdownChunker *mc = (StrfenceMarkdownChunker *)mstore;
        StrfenceChunkError cerr;
        assert(strfence_markdown_chunker_init(NULL, code, code_len, 15, &cerr) == STRFENCE_STATUS_NULL_POINTER);
        assert(strfence_markdown_chunker_init(mc, code, code_len, 0, &cerr) == STRFENCE_STATUS_ZERO_LIMIT);
        assert(strfence_markdown_chunker_init(mc, (const uint8_t *)"Go\xF0\x9F\xA6\x80", 6, 3, &cerr) ==
               STRFENCE_STATUS_LIMIT_TOO_SMALL);
        assert(cerr.offset == 2 && cerr.required == 4 && cerr.limit == 3);

        const char *const rendered[] = { "```\none\n```", "```\nthree\n```" };
        uint8_t lent[24];
        uint8_t joined[24];
        size_t pos = 0;
        StrfenceMarkdownChunk chunk;
        bool has_chunk = false;
        memcpy(lent, code, code_len);
        assert(strfence_markdown_chunker_init(mc, lent, code_len, sizeof(dst), &cerr) == STRFENCE_STATUS_OK);
        for (size_t i = 0; i < 2; i++) {
            /* Neither a `dst` inside the borrowed input nor one that is too short skips a chunk. */
            assert(strfence_markdown_chunker_next(mc, lent + code_len - 1, 4, &chunk, &has_chunk) ==
                   STRFENCE_STATUS_INVALID_ARGUMENT);
            assert(strfence_markdown_chunker_next(mc, dst, 4, &chunk, &has_chunk) == STRFENCE_STATUS_BUFFER_TOO_SMALL);
            assert(has_chunk && chunk.rendered_len == strlen(rendered[i]));
            assert(strfence_markdown_chunker_next(mc, dst, chunk.rendered_len, &chunk, &has_chunk) == STRFENCE_STATUS_OK);
            const bool first = i == 0;
            assert(has_chunk && chunk.closes_fence == first && chunk.reopens_fence != first);
            assert(memcmp(dst, rendered[i], chunk.rendered_len) == 0);
            assert(chunk.offset == pos && pos + chunk.body_len <= sizeof(joined));
            memcpy(joined + pos, lent + chunk.offset, chunk.body_len);
            pos += chunk.body_len;
        }
        assert(strfence_markdown_chunker_next(mc, dst, sizeof(dst), &chunk, &has_chunk) == STRFENCE_STATUS_OK);
        assert(!has_chunk && pos == code_len && memcmp(joined, code, code_len) == 0);
    }

    printf("strfence C smoke test passed\n");
    return 0;
}
