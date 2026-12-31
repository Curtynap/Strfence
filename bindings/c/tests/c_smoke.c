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

int main(void) {
    assert(strcmp(strfence_version(), "0.0.4") == 0);
    assert(strcmp(strfence_status_name(STRFENCE_STATUS_OK), "OK") == 0);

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

        const uint8_t *dptr = NULL;
        size_t dlen = 0;
        assert(strfence_stream_clamper_data(clamper, &dptr, &dlen) == STRFENCE_STATUS_OK);
        assert(dlen == 3 && memcmp(dptr, "caf", 3) == 0);
        strfence_stream_clamper_free(clamper);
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

    printf("strfence C smoke test passed\n");
    return 0;
}
