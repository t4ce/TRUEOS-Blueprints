//! Minimal, zero-per-token-allocation GPT-2 byte-level BPE tokenizer for Qwen3
//! `tokenizer.json`.
//!
//! HuggingFace's `tokenizers::Tokenizer::from_bytes` allocates hundreds of
//! thousands of small `String`/`HashMap` entries when deserializing Qwen3's
//! 152k-token vocab + merges, which stalled for ~234s on TRUEOS slow clocks
//! (while reading the 11.4 MB file itself took 0.07s).
//!
//! This loader keeps all token bytes in a single contiguous arena and stores
//! both `token_bytes -> id` and `(id_a, id_b) -> (rank, merged_id)` in flat
//! open-addressed hash tables (~6 allocations total). If a file uses features
//! outside the standard Qwen3 layout, callers fall back to `tokenizers`.

const EMPTY_U32: u32 = u32::MAX;
const EMPTY_U64: u64 = u64::MAX;

#[derive(Clone, Copy)]
struct Span {
    off: u32,
    len: u32,
}

#[derive(Clone, Copy)]
struct MergeSlot {
    key: u64, // (left_id << 32) | right_id
    rank: u32,
    merged: u32,
}

struct AddedToken {
    content: String,
    id: u32,
}

pub(crate) struct FastQwen3Tokenizer {
    arena: Vec<u8>,
    id_to_span: Vec<Span>,
    tok_table: Vec<u32>,
    merge_table: Vec<MergeSlot>,
    added: Vec<AddedToken>,
    byte_to_token: [u32; 256],
}

#[inline]
fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

#[inline]
fn hash_pair(key: u64) -> u64 {
    let mut x = key.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Standard GPT-2 `bytes_to_unicode` mapping: maps byte `0..=255` to a printable
/// Unicode scalar value.
fn gpt2_byte_to_char(b: u8) -> char {
    let n = b as u32;
    if (33..=126).contains(&n) || (161..=172).contains(&n) || (174..=255).contains(&n) {
        return unsafe { char::from_u32_unchecked(n) };
    }
    let mut offset = 0u32;
    for x in 0u32..n {
        if !((33..=126).contains(&x) || (161..=172).contains(&x) || (174..=255).contains(&x)) {
            offset += 1;
        }
    }
    unsafe { char::from_u32_unchecked(256 + offset) }
}

impl FastQwen3Tokenizer {
    pub(crate) fn from_json_bytes(data: &[u8]) -> Result<Self, String> {
        let mut added = Vec::new();
        let mut arena = Vec::with_capacity(2 * 1024 * 1024);
        let mut id_to_span = vec![Span { off: 0, len: 0 }; 152_064];
        let mut tok_table = vec![EMPTY_U32; 1 << 19]; // 524,288 slots for ~152k tokens (load ~0.29)

        let mut vocab_count = 0usize;
        let mut found_vocab = false;
        let mut found_merges = false;
        let mut merges_pos: Option<usize> = None;

        // Pass 1: parse top-level `added_tokens`, `model.vocab`, and locate `model.merges`.
        let mut s = Scanner::new(data);
        s.skip_ws();
        s.expect(b'{')?;
        let mut key_buf = Vec::with_capacity(256);
        let mut str_buf = Vec::with_capacity(256);

        while !s.try_consume_end(b'}')? {
            s.read_string_into(&mut key_buf)?;
            s.expect(b':')?;
            match key_buf.as_slice() {
                b"added_tokens" => {
                    s.parse_added_tokens(&mut added, &mut key_buf, &mut str_buf)?;
                }
                b"model" => {
                    s.expect(b'{')?;
                    while !s.try_consume_end(b'}')? {
                        s.read_string_into(&mut key_buf)?;
                        s.expect(b':')?;
                        match key_buf.as_slice() {
                            b"type" => {
                                s.read_string_into(&mut str_buf)?;
                                if str_buf.as_slice() != b"BPE" {
                                    return Err("tokenizer model is not BPE".to_owned());
                                }
                            }
                            b"vocab" => {
                                found_vocab = true;
                                s.expect(b'{')?;
                                while !s.try_consume_end(b'}')? {
                                    s.read_string_into(&mut str_buf)?;
                                    s.expect(b':')?;
                                    let id = s.read_u32()?;
                                    let id_usize = id as usize;
                                    if id_usize >= id_to_span.len() {
                                        id_to_span.resize(id_usize + 1, Span { off: 0, len: 0 });
                                    }
                                    let off = u32::try_from(arena.len())
                                        .map_err(|_| "tokenizer arena overflow".to_owned())?;
                                    let len = u32::try_from(str_buf.len())
                                        .map_err(|_| "tokenizer token too long".to_owned())?;
                                    arena.extend_from_slice(&str_buf);
                                    id_to_span[id_usize] = Span { off, len };

                                    if vocab_count * 2 >= tok_table.len() {
                                        grow_tok_table(&mut tok_table, &arena, &id_to_span);
                                    }
                                    insert_tok(&mut tok_table, &arena, &id_to_span, &str_buf, id);
                                    vocab_count += 1;
                                    s.eat_optional_comma();
                                }
                            }
                            b"merges" => {
                                merges_pos = Some(s.pos);
                                s.skip_value()?;
                            }
                            _ => s.skip_value()?,
                        }
                        s.eat_optional_comma();
                    }
                }
                _ => s.skip_value()?,
            }
            s.eat_optional_comma();
        }

        if !found_vocab || vocab_count == 0 {
            return Err("tokenizer missing model.vocab".to_owned());
        }
        let Some(merges_start) = merges_pos else {
            return Err("tokenizer missing model.merges".to_owned());
        };

        // Ensure added tokens are also mapped by longest-match first.
        added.sort_by(|a, b| b.content.len().cmp(&a.content.len()));

        // Pass 2: parse `model.merges` directly into the open-addressed pair table.
        let mut merge_table = vec![
            MergeSlot {
                key: EMPTY_U64,
                rank: 0,
                merged: 0,
            };
            1 << 19
        ];
        let mut merge_count = 0usize;
        let mut left_buf = Vec::with_capacity(128);
        let mut right_buf = Vec::with_capacity(128);
        let mut merged_buf = Vec::with_capacity(256);

        let mut ms = Scanner::new(data);
        ms.pos = merges_start;
        ms.expect(b'[')?;
        let mut rank = 0u32;
        while !ms.try_consume_end(b']')? {
            ms.skip_ws();
            if ms.peek() == Some(b'[') {
                // Modern format: ["a", "b"]
                ms.pos += 1;
                ms.read_string_into(&mut left_buf)?;
                ms.expect(b',')?;
                ms.read_string_into(&mut right_buf)?;
                ms.expect(b']')?;
            } else {
                // Legacy format: "a b"
                ms.read_string_into(&mut str_buf)?;
                let Some(sp) = str_buf.iter().position(|&b| b == b' ') else {
                    return Err("invalid legacy BPE merge entry".to_owned());
                };
                left_buf.clear();
                left_buf.extend_from_slice(&str_buf[..sp]);
                right_buf.clear();
                right_buf.extend_from_slice(&str_buf[sp + 1..]);
            }

            if let (Some(a), Some(b)) = (
                lookup_tok(&tok_table, &arena, &id_to_span, &left_buf),
                lookup_tok(&tok_table, &arena, &id_to_span, &right_buf),
            ) {
                merged_buf.clear();
                merged_buf.extend_from_slice(&left_buf);
                merged_buf.extend_from_slice(&right_buf);
                if let Some(m) = lookup_tok(&tok_table, &arena, &id_to_span, &merged_buf) {
                    if merge_count * 2 >= merge_table.len() {
                        grow_merge_table(&mut merge_table);
                    }
                    let key = ((a as u64) << 32) | (b as u64);
                    if insert_merge(&mut merge_table, key, rank, m) {
                        merge_count += 1;
                    }
                }
            }
            rank += 1;
            ms.eat_optional_comma();
            found_merges = true;
        }

        if !found_merges {
            return Err("tokenizer missing merges entries".to_owned());
        }

        // Precompute direct byte -> base token ID lookup table for all 256 bytes.
        let mut byte_to_token = [EMPTY_U32; 256];
        let mut tmp = [0u8; 4];
        for b in 0u8..=255 {
            let ch = gpt2_byte_to_char(b);
            let encoded = ch.encode_utf8(&mut tmp).as_bytes();
            let Some(id) = lookup_tok(&tok_table, &arena, &id_to_span, encoded) else {
                return Err(format!("tokenizer missing GPT-2 byte token for byte {b:#04x}"));
            };
            byte_to_token[b as usize] = id;
        }

        Ok(Self {
            arena,
            id_to_span,
            tok_table,
            merge_table,
            added,
            byte_to_token,
        })
    }

    pub(crate) fn encode(&self, text: &str) -> Vec<u32> {
        let mut out = Vec::with_capacity(text.len() / 2 + 8);
        let mut work = Vec::with_capacity(64);
        let bytes = text.as_bytes();
        let mut i = 0usize;
        let mut seg_start = 0usize;

        while i < bytes.len() {
            let rest = &text[i..];
            let mut matched = None;
            for tok in &self.added {
                if rest.starts_with(tok.content.as_str()) {
                    matched = Some((tok.content.len(), tok.id));
                    break;
                }
            }
            if let Some((len, id)) = matched {
                if seg_start < i {
                    self.encode_segment(&text[seg_start..i], &mut work, &mut out);
                }
                out.push(id);
                i += len;
                seg_start = i;
            } else {
                let step = text[i..].chars().next().map_or(1, char::len_utf8);
                i += step;
            }
        }
        if seg_start < bytes.len() {
            self.encode_segment(&text[seg_start..], &mut work, &mut out);
        }
        out
    }

    fn encode_segment(&self, seg: &str, work: &mut Vec<u32>, out: &mut Vec<u32>) {
        let mut pos = 0usize;
        while pos < seg.len() {
            let len = next_qwen3_pretoken_len(&seg[pos..]);
            let piece = &seg[pos..pos + len];
            pos += len;

            work.clear();
            for &b in piece.as_bytes() {
                work.push(self.byte_to_token[b as usize]);
            }
            while work.len() >= 2 {
                let mut best_rank = u32::MAX;
                let mut best_idx = usize::MAX;
                let mut best_merged = 0u32;
                for idx in 0..work.len() - 1 {
                    let key = ((work[idx] as u64) << 32) | (work[idx + 1] as u64);
                    if let Some((rank, merged)) = lookup_merge(&self.merge_table, key) {
                        if rank < best_rank {
                            best_rank = rank;
                            best_idx = idx;
                            best_merged = merged;
                        }
                    }
                }
                if best_idx == usize::MAX {
                    break;
                }
                work[best_idx] = best_merged;
                work.remove(best_idx + 1);
            }
            out.extend_from_slice(work);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn vocab_size(&self) -> usize {
        self.id_to_span.len()
    }

    #[allow(dead_code)]
    pub(crate) fn lookup_piece(&self, piece: &str) -> Option<u32> {
        lookup_tok(&self.tok_table, &self.arena, &self.id_to_span, piece.as_bytes())
    }
}

/// Matches Qwen3's GPT-4/cl100k-style regex without compiling `fancy_regex`:
/// `(?i:'s|'t|'re|'ve|'m|'ll|'d)|[^\r\n\p{L}\p{N}]?\p{L}+|\p{N}| ?[^\s\p{L}\p{N}]+[\r\n]*|\s*[\r\n]+|\s+(?!\S)|\s+`
fn next_qwen3_pretoken_len(s: &str) -> usize {
    let mut chars = s.char_indices();
    let Some((_, c0)) = chars.next() else {
        return 0;
    };

    // 1. Contractions: (?i:'s|'t|'re|'ve|'m|'ll|'d)
    if c0 == '\'' && s.len() >= 2 {
        let b1 = s.as_bytes()[1].to_ascii_lowercase();
        if matches!(b1, b's' | b't' | b'm' | b'd') {
            return 2;
        }
        if s.len() >= 3 {
            let b2 = s.as_bytes()[2].to_ascii_lowercase();
            if (b1 == b'r' && b2 == b'e')
                || (b1 == b'v' && b2 == b'e')
                || (b1 == b'l' && b2 == b'l')
            {
                return 3;
            }
        }
    }

    // 2. [^\r\n\p{L}\p{N}]?\p{L}+
    let is_word = |c: char| c.is_alphabetic();
    let is_num = |c: char| c.is_numeric();
    if is_word(c0) {
        let mut end = c0.len_utf8();
        for (idx, c) in chars {
            if is_word(c) {
                end = idx + c.len_utf8();
            } else {
                break;
            }
        }
        return end;
    }
    if c0 != '\r' && c0 != '\n' && !is_num(c0) {
        let mut look = chars.clone();
        if let Some((i1, c1)) = look.next() {
            if is_word(c1) {
                let mut end = i1 + c1.len_utf8();
                for (idx, c) in look {
                    if is_word(c) {
                        end = idx + c.len_utf8();
                    } else {
                        break;
                    }
                }
                return end;
            }
        }
    }

    // 3. \p{N} (Qwen3 splits digits individually)
    if is_num(c0) {
        return c0.len_utf8();
    }

    // 4.  ?[^\s\p{L}\p{N}]+[\r\n]*
    let is_punct = |c: char| !c.is_whitespace() && !is_word(c) && !is_num(c);
    if is_punct(c0) || c0 == ' ' {
        let mut look = chars.clone();
        let mut end = 0usize;
        let mut got_punct = is_punct(c0);
        if got_punct {
            end = c0.len_utf8();
        }
        while let Some((idx, c)) = look.next() {
            if is_punct(c) {
                got_punct = true;
                end = idx + c.len_utf8();
            } else {
                if got_punct && (c == '\r' || c == '\n') {
                    end = idx + c.len_utf8();
                    for (j, cn) in look {
                        if cn == '\r' || cn == '\n' {
                            end = j + cn.len_utf8();
                        } else {
                            break;
                        }
                    }
                }
                break;
            }
        }
        if got_punct {
            return end;
        }
    }

    // 5. \s*[\r\n]+  |  6. \s+(?!\S)  |  7. \s+
    if c0.is_whitespace() {
        let mut end = c0.len_utf8();
        let mut last_nl_end = if c0 == '\r' || c0 == '\n' { end } else { 0 };
        let mut prev_ws_end = 0usize;
        let mut cur_end = end;
        let mut next_is_non_ws = false;
        for (idx, c) in chars {
            if c.is_whitespace() {
                prev_ws_end = cur_end;
                cur_end = idx + c.len_utf8();
                end = cur_end;
                if c == '\r' || c == '\n' {
                    last_nl_end = cur_end;
                }
            } else {
                next_is_non_ws = true;
                break;
            }
        }
        if last_nl_end > 0 {
            return last_nl_end;
        }
        if next_is_non_ws && prev_ws_end > 0 {
            return prev_ws_end;
        }
        return end;
    }

    c0.len_utf8()
}

#[inline]
fn tok_bytes<'a>(arena: &'a [u8], id_to_span: &[Span], id: u32) -> &'a [u8] {
    let sp = id_to_span[id as usize];
    &arena[sp.off as usize..(sp.off + sp.len) as usize]
}

#[inline]
fn insert_tok(table: &mut [u32], arena: &[u8], id_to_span: &[Span], bytes: &[u8], id: u32) {
    let mask = table.len() - 1;
    let mut slot = (hash_bytes(bytes) as usize) & mask;
    loop {
        let cur = table[slot];
        if cur == EMPTY_U32 {
            table[slot] = id;
            return;
        }
        if tok_bytes(arena, id_to_span, cur) == bytes {
            table[slot] = id;
            return;
        }
        slot = (slot + 1) & mask;
    }
}

#[inline]
fn lookup_tok(table: &[u32], arena: &[u8], id_to_span: &[Span], bytes: &[u8]) -> Option<u32> {
    let mask = table.len() - 1;
    let mut slot = (hash_bytes(bytes) as usize) & mask;
    loop {
        let cur = table[slot];
        if cur == EMPTY_U32 {
            return None;
        }
        if tok_bytes(arena, id_to_span, cur) == bytes {
            return Some(cur);
        }
        slot = (slot + 1) & mask;
    }
}

fn grow_tok_table(table: &mut Vec<u32>, arena: &[u8], id_to_span: &[Span]) {
    let mut next = vec![EMPTY_U32; table.len() * 2];
    for &id in table.iter() {
        if id != EMPTY_U32 {
            let b = tok_bytes(arena, id_to_span, id);
            insert_tok(&mut next, arena, id_to_span, b, id);
        }
    }
    *table = next;
}

#[inline]
fn insert_merge(table: &mut [MergeSlot], key: u64, rank: u32, merged: u32) -> bool {
    let mask = table.len() - 1;
    let mut slot = (hash_pair(key) as usize) & mask;
    loop {
        let cur = &mut table[slot];
        if cur.key == EMPTY_U64 {
            *cur = MergeSlot { key, rank, merged };
            return true;
        }
        if cur.key == key {
            return false;
        }
        slot = (slot + 1) & mask;
    }
}

#[inline]
fn lookup_merge(table: &[MergeSlot], key: u64) -> Option<(u32, u32)> {
    let mask = table.len() - 1;
    let mut slot = (hash_pair(key) as usize) & mask;
    loop {
        let cur = table[slot];
        if cur.key == EMPTY_U64 {
            return None;
        }
        if cur.key == key {
            return Some((cur.rank, cur.merged));
        }
        slot = (slot + 1) & mask;
    }
}

fn grow_merge_table(table: &mut Vec<MergeSlot>) {
    let mut next = vec![
        MergeSlot {
            key: EMPTY_U64,
            rank: 0,
            merged: 0,
        };
        table.len() * 2
    ];
    for &s in table.iter() {
        if s.key != EMPTY_U64 {
            insert_merge(&mut next, s.key, s.rank, s.merged);
        }
    }
    *table = next;
}

struct Scanner<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Scanner<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    fn skip_ws(&mut self) {
        while self.pos < self.data.len() {
            match self.data[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    #[inline]
    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.data.get(self.pos).copied()
    }

    #[inline]
    fn expect(&mut self, ch: u8) -> Result<(), String> {
        self.skip_ws();
        match self.data.get(self.pos) {
            Some(&b) if b == ch => {
                self.pos += 1;
                Ok(())
            }
            other => Err(format!(
                "tokenizer json expected '{}' at byte {}, got {other:?}",
                ch as char, self.pos
            )),
        }
    }

    #[inline]
    fn eat_optional_comma(&mut self) {
        self.skip_ws();
        if self.data.get(self.pos) == Some(&b',') {
            self.pos += 1;
        }
    }

    #[inline]
    fn try_consume_end(&mut self, end: u8) -> Result<bool, String> {
        self.skip_ws();
        if self.pos >= self.data.len() {
            return Err("unexpected EOF in tokenizer json".to_owned());
        }
        if self.data[self.pos] == end {
            self.pos += 1;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn read_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.data.len() {
            return Err("truncated \\uXXXX escape".to_owned());
        }
        let mut val = 0u16;
        for i in 0..4 {
            let b = self.data[self.pos + i];
            let d = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => return Err("invalid hex digit in \\uXXXX escape".to_owned()),
            };
            val = (val << 4) | d;
        }
        self.pos += 4;
        Ok(val)
    }

    fn read_string_into(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        self.expect(b'"')?;
        out.clear();
        let mut run_start = self.pos;
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            if b == b'"' {
                out.extend_from_slice(&self.data[run_start..self.pos]);
                self.pos += 1;
                return Ok(());
            }
            if b == b'\\' {
                out.extend_from_slice(&self.data[run_start..self.pos]);
                self.pos += 1;
                if self.pos >= self.data.len() {
                    return Err("truncated escape in tokenizer json".to_owned());
                }
                let esc = self.data[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push(b'"'),
                    b'\\' => out.push(b'\\'),
                    b'/' => out.push(b'/'),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0c),
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'u' => {
                        let u1 = self.read_hex4()?;
                        let ch = if (0xD800..=0xDBFF).contains(&u1) {
                            if self.pos + 2 <= self.data.len()
                                && self.data[self.pos] == b'\\'
                                && self.data[self.pos + 1] == b'u'
                            {
                                self.pos += 2;
                                let u2 = self.read_hex4()?;
                                let code = 0x10000
                                    + (((u1 as u32 - 0xD800) << 10) | (u2 as u32 - 0xDC00));
                                char::from_u32(code)
                                    .ok_or_else(|| "invalid surrogate pair".to_owned())?
                            } else {
                                return Err("unpaired high surrogate in json".to_owned());
                            }
                        } else {
                            char::from_u32(u1 as u32)
                                .ok_or_else(|| "invalid unicode scalar in json".to_owned())?
                        };
                        let mut tmp = [0u8; 4];
                        out.extend_from_slice(ch.encode_utf8(&mut tmp).as_bytes());
                    }
                    _ => return Err(format!("unknown json escape '\\{}'", esc as char)),
                }
                run_start = self.pos;
            } else {
                self.pos += 1;
            }
        }
        Err("unterminated string in tokenizer json".to_owned())
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        self.skip_ws();
        let mut val = 0u32;
        let mut any = false;
        while self.pos < self.data.len() {
            let b = self.data[self.pos];
            if b.is_ascii_digit() {
                val = val
                    .checked_mul(10)
                    .and_then(|v| v.checked_add((b - b'0') as u32))
                    .ok_or_else(|| "u32 overflow in tokenizer json".to_owned())?;
                self.pos += 1;
                any = true;
            } else {
                break;
            }
        }
        if !any {
            return Err(format!("expected integer at byte {}", self.pos));
        }
        Ok(val)
    }

    fn parse_added_tokens(
        &mut self,
        added: &mut Vec<AddedToken>,
        key_buf: &mut Vec<u8>,
        str_buf: &mut Vec<u8>,
    ) -> Result<(), String> {
        self.expect(b'[')?;
        while !self.try_consume_end(b']')? {
            self.expect(b'{')?;
            let mut id = None;
            let mut content = None;
            while !self.try_consume_end(b'}')? {
                self.read_string_into(key_buf)?;
                self.expect(b':')?;
                match key_buf.as_slice() {
                    b"id" => id = Some(self.read_u32()?),
                    b"content" => {
                        self.read_string_into(str_buf)?;
                        content = Some(
                            std::str::from_utf8(str_buf)
                                .map_err(|e| format!("non-UTF8 added token: {e}"))?
                                .to_owned(),
                        );
                    }
                    _ => self.skip_value()?,
                }
                self.eat_optional_comma();
            }
            if let (Some(id), Some(content)) = (id, content) {
                added.push(AddedToken { content, id });
            }
            self.eat_optional_comma();
        }
        Ok(())
    }

    fn skip_value(&mut self) -> Result<(), String> {
        self.skip_ws();
        let Some(&b) = self.data.get(self.pos) else {
            return Err("unexpected EOF skipping json value".to_owned());
        };
        match b {
            b'"' => {
                self.pos += 1;
                while self.pos < self.data.len() {
                    match self.data[self.pos] {
                        b'\\' => self.pos += 2,
                        b'"' => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => self.pos += 1,
                    }
                }
                Err("unterminated string while skipping".to_owned())
            }
            b'{' | b'[' => {
                let mut depth = 0usize;
                while self.pos < self.data.len() {
                    match self.data[self.pos] {
                        b'{' | b'[' => {
                            depth += 1;
                            self.pos += 1;
                        }
                        b'}' | b']' => {
                            depth -= 1;
                            self.pos += 1;
                            if depth == 0 {
                                return Ok(());
                            }
                        }
                        b'"' => {
                            self.pos += 1;
                            while self.pos < self.data.len() {
                                match self.data[self.pos] {
                                    b'\\' => self.pos += 2,
                                    b'"' => {
                                        self.pos += 1;
                                        break;
                                    }
                                    _ => self.pos += 1,
                                }
                            }
                        }
                        _ => self.pos += 1,
                    }
                }
                Err("unterminated container while skipping".to_owned())
            }
            _ => {
                while self.pos < self.data.len() {
                    if matches!(self.data[self.pos], b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
                    {
                        return Ok(());
                    }
                    self.pos += 1;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_qwen3_tokenizer_roundtrip_full_256_bytes_and_merges() {
        let mut vocab_entries = Vec::new();
        let mut tmp = [0u8; 4];
        for b in 0u8..=255 {
            let ch = gpt2_byte_to_char(b);
            let s = ch.encode_utf8(&mut tmp);
            let esc = serde_json::to_string(s).unwrap();
            vocab_entries.push(format!("{esc}: {b}"));
        }
        // Merged tokens
        let extras = [
            ("he", 256),
            ("ll", 257),
            ("hell", 258),
            ("hello", 259),
            ("\u{0120}w", 260),
            ("or", 261),
            ("ld", 262),
            ("\u{0120}world", 263),
            ("\u{010a}\u{010a}", 264),
        ];
        for (tok, id) in extras {
            vocab_entries.push(format!("{}: {id}", serde_json::to_string(tok).unwrap()));
        }
        let json = format!(
            r#"{{
                "added_tokens": [
                    {{"id": 151644, "content": "<|im_start|>", "special": true}},
                    {{"id": 151645, "content": "<|im_end|>", "special": true}},
                    {{"id": 151667, "content": "<think>", "special": true}},
                    {{"id": 151668, "content": "</think>", "special": true}}
                ],
                "model": {{
                    "type": "BPE",
                    "vocab": {{ {} }},
                    "merges": [
                        ["h", "e"],
                        ["l", "l"],
                        ["he", "ll"],
                        ["hell", "o"],
                        ["\u0120", "w"],
                        ["o", "r"],
                        ["l", "d"],
                        ["\u0120w", "or"],
                        ["\u0120wor", "ld"],
                        ["\u010a", "\u010a"]
                    ]
                }}
            }}"#,
            vocab_entries.join(",")
        );

        let tok = FastQwen3Tokenizer::from_json_bytes(json.as_bytes()).unwrap();
        let ids = tok.encode("<|im_start|>hello<|im_end|>\n<think>\n\n</think>\n\n");
        assert_eq!(
            ids,
            vec![151644, 259, 151645, b'\n' as u32, 151667, 264, 151668, 264]
        );
        // Verify single-digit splitting
        assert_eq!(tok.encode("12"), vec![b'1' as u32, b'2' as u32]);
    }
}
