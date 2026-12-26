//! Single-file pinned GGUF v3 loader for LFM2.5-350M-Q8_0.
//!
//! Reads `LFM2.5-350M-Q8_0.gguf` once in bounded chunks with incremental
//! SHA-256 verification and cooperative yielding. From that single buffer:
//! - all 93 Q8_0 matrices are sliced directly in-place (zero copy),
//! - all 55 F32 normalization/shortconv tensors are extracted as `Vec<f32>`,
//! - tokenizer metadata is converted in memory to the `LFTOK1\0\0` artifact
//!   accepted by `trueos_lfm25_cpu::Lfm25Tokenizer::from_artifact`.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use trueos_lfm25_cpu::{self as cpu, Lfm25Tokenizer};
use trueos_lfm25_model::lfm25::{self, NativeTensorDescriptor, TensorFormat};

const GGUF_MAGIC: &[u8; 4] = b"GGUF";
const TOKENIZER_MAGIC: &[u8; 8] = b"LFTOK1\0\0";
const TOKENIZER_VERSION: u32 = 1;

const GGUF_TYPE_F32: u32 = 0;
const GGUF_TYPE_Q8_0: u32 = 8;

const GGUF_META_U8: u32 = 0;
const GGUF_META_I8: u32 = 1;
const GGUF_META_U16: u32 = 2;
const GGUF_META_I16: u32 = 3;
const GGUF_META_U32: u32 = 4;
const GGUF_META_I32: u32 = 5;
const GGUF_META_F32: u32 = 6;
const GGUF_META_BOOL: u32 = 7;
const GGUF_META_STRING: u32 = 8;
const GGUF_META_ARRAY: u32 = 9;
const GGUF_META_U64: u32 = 10;
const GGUF_META_I64: u32 = 11;
const GGUF_META_F64: u32 = 12;

const READ_CHUNK_BYTES: usize = 256 * 1024;
const YIELD_SLICE: Duration = Duration::from_millis(12);

pub struct LoadedLfm25 {
    gguf: Vec<u8>,
    q8_ranges: Vec<Option<(usize, usize)>>,
    f32_tensors: Vec<Option<Vec<f32>>>,
    tokenizer: Lfm25Tokenizer,
    tool_call_start_id: u32,
    tool_call_end_id: u32,
}

impl LoadedLfm25 {
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let mut file = File::open(path)
            .map_err(|error| format!("open {}: {error}", path.display()))?;
        let meta = file
            .metadata()
            .map_err(|error| format!("stat {}: {error}", path.display()))?;
        let expected_bytes = u64::from(lfm25::PINNED_GGUF_BYTES);
        if meta.len() != expected_bytes {
            return Err(format!(
                "GGUF size mismatch for {}: observed {} != expected {}",
                path.display(),
                meta.len(),
                expected_bytes
            ));
        }

        let total_bytes = usize::try_from(expected_bytes)
            .map_err(|_| String::from("GGUF size overflows usize"))?;
        let mut gguf = Vec::new();
        gguf.try_reserve_exact(total_bytes)
            .map_err(|_| String::from("out of memory reserving LFM2.5 GGUF buffer"))?;
        gguf.resize(total_bytes, 0);

        let mut hasher = Sha256::new();
        let mut offset = 0usize;
        let mut last_yield = Instant::now();
        while offset < total_bytes {
            let end = total_bytes.min(offset + READ_CHUNK_BYTES);
            let read = file
                .read(&mut gguf[offset..end])
                .map_err(|error| format!("read {} at {offset}: {error}", path.display()))?;
            if read == 0 {
                return Err(format!(
                    "unexpected EOF reading {} at {offset}/{total_bytes}",
                    path.display()
                ));
            }
            hasher.update(&gguf[offset..offset + read]);
            offset += read;
            if last_yield.elapsed() >= YIELD_SLICE {
                std::thread::yield_now();
                last_yield = Instant::now();
            }
        }

        let observed_hash: [u8; 32] = hasher.finalize().into();
        if observed_hash != lfm25::PINNED_GGUF_SHA256 {
            return Err(format!(
                "GGUF SHA-256 mismatch for {}: {}",
                path.display(),
                hex(&observed_hash)
            ));
        }

        let parsed = parse_gguf(&gguf)?;
        let (tokenizer_artifact, tool_call_start_id, tool_call_end_id) =
            build_tokenizer_artifact(parsed.metadata)?;
        let tokenizer = Lfm25Tokenizer::from_artifact(&tokenizer_artifact)
            .map_err(|error| format!("tokenizer artifact rejected: {error:?}"))?;

        let mut q8_ranges = vec![None; lfm25::MODEL_TENSOR_COUNT];
        let mut f32_tensors = vec![None; lfm25::MODEL_TENSOR_COUNT];
        let mut q8_count = 0usize;
        let mut q8_values = 0u64;
        let mut q8_bytes = 0u64;
        let mut f32_count = 0usize;

        for (tensor_id, ((tensor, name), descriptor)) in parsed
            .tensors
            .iter()
            .zip(lfm25::generated::TENSOR_NAMES)
            .zip(lfm25::generated::TENSORS)
            .enumerate()
        {
            let expected_type = match TensorFormat::from_raw(descriptor.format) {
                Some(TensorFormat::Bf16Le) => GGUF_TYPE_F32,
                Some(TensorFormat::Q8_0) => GGUF_TYPE_Q8_0,
                None => return Err(format!("tensor {tensor_id} has invalid generated format")),
            };
            let expected_dimensions = if descriptor.rank == 1 {
                vec![u64::from(descriptor.ggml_ne0)]
            } else {
                vec![u64::from(descriptor.ggml_ne0), u64::from(descriptor.ggml_ne1)]
            };
            if descriptor.tensor_id as usize != tensor_id
                || tensor.name != name
                || tensor.dimensions != expected_dimensions
                || tensor.source_type != expected_type
            {
                return Err(format!(
                    "tensor {tensor_id} mismatch: {} {:?} type {}",
                    tensor.name, tensor.dimensions, tensor.source_type
                ));
            }

            let start = parsed
                .data_offset
                .checked_add(tensor.relative_offset)
                .ok_or_else(|| format!("{} offset overflow", tensor.name))?;

            match expected_type {
                GGUF_TYPE_Q8_0 => {
                    let byte_len = descriptor.native_bytes as usize;
                    let end = start
                        .checked_add(byte_len)
                        .ok_or_else(|| format!("{} range overflow", tensor.name))?;
                    let matrix = gguf
                        .get(start..end)
                        .ok_or_else(|| format!("{} extends past GGUF", tensor.name))?;
                    cpu::validate_q8_vnni_matrix(
                        matrix,
                        descriptor.ggml_ne1 as usize,
                        descriptor.ggml_ne0 as usize,
                    )
                    .map_err(|error| format!("validate {}: {error:?}", tensor.name))?;
                    q8_ranges[tensor_id] = Some((start, end));
                    q8_count += 1;
                    q8_values = q8_values
                        .checked_add(u64::from(descriptor.ggml_ne0) * u64::from(descriptor.ggml_ne1))
                        .ok_or_else(|| String::from("q8 value count overflow"))?;
                    q8_bytes = q8_bytes
                        .checked_add(u64::from(descriptor.native_bytes))
                        .ok_or_else(|| String::from("q8 byte count overflow"))?;
                }
                GGUF_TYPE_F32 => {
                    let elements = (descriptor.ggml_ne0 as usize)
                        .checked_mul(descriptor.ggml_ne1 as usize)
                        .ok_or_else(|| format!("{} element count overflow", tensor.name))?;
                    let byte_len = elements
                        .checked_mul(4)
                        .ok_or_else(|| format!("{} byte count overflow", tensor.name))?;
                    let end = start
                        .checked_add(byte_len)
                        .ok_or_else(|| format!("{} range overflow", tensor.name))?;
                    let source = gguf
                        .get(start..end)
                        .ok_or_else(|| format!("{} extends past GGUF", tensor.name))?;
                    let mut values = Vec::with_capacity(elements);
                    for chunk in source.chunks_exact(4) {
                        let word: [u8; 4] = chunk
                            .try_into()
                            .map_err(|_| format!("{} bad f32 chunk", tensor.name))?;
                        let value = f32::from_le_bytes(word);
                        if !value.is_finite() {
                            return Err(format!("{} contains non-finite f32", tensor.name));
                        }
                        values.push(value);
                    }
                    f32_tensors[tensor_id] = Some(values);
                    f32_count += 1;
                }
                _ => return Err(format!("unsupported tensor type for {}", tensor.name)),
            }

            if last_yield.elapsed() >= YIELD_SLICE {
                std::thread::yield_now();
                last_yield = Instant::now();
            }
        }

        if q8_count != cpu::LFM25_Q8_PROJECTION_TENSOR_COUNT
            || q8_values != cpu::LFM25_Q8_PROJECTION_QUANTIZED_VALUES
            || q8_bytes != cpu::LFM25_Q8_WEIGHT_BYTES_PER_TOKEN
            || f32_count != cpu::F32_SIDECAR_TENSOR_COUNT
        {
            return Err(format!(
                "unexpected tensor totals: q8={q8_count} values={q8_values} bytes={q8_bytes} f32={f32_count}"
            ));
        }

        Ok(Self {
            gguf,
            q8_ranges,
            f32_tensors,
            tokenizer,
            tool_call_start_id,
            tool_call_end_id,
        })
    }

    pub fn q8_matrix(&self, descriptor: NativeTensorDescriptor) -> Result<&[u8], String> {
        let Some((start, end)) = self
            .q8_ranges
            .get(descriptor.tensor_id as usize)
            .copied()
            .flatten()
        else {
            return Err(format!("tensor {} is not Q8_0", descriptor.tensor_id));
        };
        self.gguf
            .get(start..end)
            .ok_or_else(|| format!("tensor {} slice out of bounds", descriptor.tensor_id))
    }

    pub fn f32_tensor(&self, descriptor: NativeTensorDescriptor) -> Result<&[f32], String> {
        self.f32_tensors
            .get(descriptor.tensor_id as usize)
            .and_then(Option::as_deref)
            .ok_or_else(|| format!("tensor {} is not F32", descriptor.tensor_id))
    }

    pub const fn tokenizer(&self) -> &Lfm25Tokenizer {
        &self.tokenizer
    }

    pub const fn tool_call_start_id(&self) -> u32 {
        self.tool_call_start_id
    }

    pub const fn tool_call_end_id(&self) -> u32 {
        self.tool_call_end_id
    }
}

#[derive(Default)]
struct TokenizerMetadata {
    model: Option<String>,
    pre: Option<String>,
    tokens: Option<Vec<String>>,
    token_types: Option<Vec<i32>>,
    merges: Option<Vec<String>>,
    bos: Option<u32>,
    eos: Option<u32>,
    pad: Option<u32>,
    add_bos: Option<bool>,
}

struct TensorHeader {
    name: String,
    dimensions: Vec<u64>,
    source_type: u32,
    relative_offset: usize,
}

struct ParsedGguf {
    metadata: TokenizerMetadata,
    data_offset: usize,
    tensors: Vec<TensorHeader>,
}

struct Reader<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl Reader<'_> {
    fn take(&mut self, bytes: usize) -> Result<&[u8], String> {
        let end = self
            .offset
            .checked_add(bytes)
            .ok_or_else(|| String::from("GGUF offset overflow"))?;
        let value = self
            .bytes
            .get(self.offset..end)
            .ok_or_else(|| String::from("unexpected end of GGUF"))?;
        self.offset = end;
        Ok(value)
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(
            self.take(4)?
                .try_into()
                .map_err(|_| String::from("invalid u32"))?,
        ))
    }

    fn i32(&mut self) -> Result<i32, String> {
        Ok(i32::from_le_bytes(
            self.take(4)?
                .try_into()
                .map_err(|_| String::from("invalid i32"))?,
        ))
    }

    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(
            self.take(8)?
                .try_into()
                .map_err(|_| String::from("invalid u64"))?,
        ))
    }

    fn string(&mut self) -> Result<String, String> {
        let bytes =
            usize::try_from(self.u64()?).map_err(|_| String::from("GGUF string is too large"))?;
        String::from_utf8(self.take(bytes)?.to_vec())
            .map_err(|_| String::from("GGUF string is not UTF-8"))
    }

    fn string_array(&mut self, value_type: u32, key: &str) -> Result<Vec<String>, String> {
        if value_type != GGUF_META_ARRAY || self.u32()? != GGUF_META_STRING {
            return Err(format!("{key} is not a string array"));
        }
        let count =
            usize::try_from(self.u64()?).map_err(|_| format!("{key} array is too large"))?;
        let mut values = Vec::with_capacity(count);
        for _ in 0..count {
            values.push(self.string()?);
        }
        Ok(values)
    }

    fn i32_array(&mut self, value_type: u32, key: &str) -> Result<Vec<i32>, String> {
        if value_type != GGUF_META_ARRAY || self.u32()? != GGUF_META_I32 {
            return Err(format!("{key} is not an i32 array"));
        }
        let count =
            usize::try_from(self.u64()?).map_err(|_| format!("{key} array is too large"))?;
        let mut values = Vec::with_capacity(count);
        for _ in 0..count {
            values.push(self.i32()?);
        }
        Ok(values)
    }

    fn typed_string(&mut self, value_type: u32, key: &str) -> Result<String, String> {
        if value_type != GGUF_META_STRING {
            return Err(format!("{key} is not a string"));
        }
        self.string()
    }

    fn typed_u32(&mut self, value_type: u32, key: &str) -> Result<u32, String> {
        if value_type != GGUF_META_U32 {
            return Err(format!("{key} is not a u32"));
        }
        self.u32()
    }

    fn typed_bool(&mut self, value_type: u32, key: &str) -> Result<bool, String> {
        if value_type != GGUF_META_BOOL {
            return Err(format!("{key} is not a bool"));
        }
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(format!("{key} has an invalid bool")),
        }
    }

    fn skip_value(&mut self, value_type: u32) -> Result<(), String> {
        match value_type {
            GGUF_META_U8 | GGUF_META_I8 | GGUF_META_BOOL => {
                self.take(1)?;
            }
            GGUF_META_U16 | GGUF_META_I16 => {
                self.take(2)?;
            }
            GGUF_META_U32 | GGUF_META_I32 | GGUF_META_F32 => {
                self.take(4)?;
            }
            GGUF_META_U64 | GGUF_META_I64 | GGUF_META_F64 => {
                self.take(8)?;
            }
            GGUF_META_STRING => {
                let bytes = usize::try_from(self.u64()?)
                    .map_err(|_| String::from("GGUF string is too large"))?;
                self.take(bytes)?;
            }
            GGUF_META_ARRAY => {
                let element_type = self.u32()?;
                let count = self.u64()?;
                for _ in 0..count {
                    self.skip_value(element_type)?;
                }
            }
            other => return Err(format!("unsupported GGUF metadata type {other}")),
        }
        Ok(())
    }
}

fn parse_gguf(bytes: &[u8]) -> Result<ParsedGguf, String> {
    let mut reader = Reader { bytes, offset: 0 };
    if reader.take(4)? != GGUF_MAGIC {
        return Err(String::from("bad GGUF magic"));
    }
    let version = reader.u32()?;
    if version != 3 {
        return Err(format!("GGUF version {version}, expected 3"));
    }
    let tensor_count =
        usize::try_from(reader.u64()?).map_err(|_| String::from("tensor count is too large"))?;
    let metadata_count = reader.u64()?;
    if tensor_count != lfm25::MODEL_TENSOR_COUNT {
        return Err(format!(
            "GGUF tensor count {tensor_count} != {}",
            lfm25::MODEL_TENSOR_COUNT
        ));
    }

    let mut alignment = 32usize;
    let mut metadata = TokenizerMetadata::default();
    for _ in 0..metadata_count {
        let key = reader.string()?;
        let value_type = reader.u32()?;
        match key.as_str() {
            "general.alignment" => {
                alignment = reader.typed_u32(value_type, &key)? as usize;
            }
            "tokenizer.ggml.model" => metadata.model = Some(reader.typed_string(value_type, &key)?),
            "tokenizer.ggml.pre" => metadata.pre = Some(reader.typed_string(value_type, &key)?),
            "tokenizer.ggml.tokens" => {
                metadata.tokens = Some(reader.string_array(value_type, &key)?);
            }
            "tokenizer.ggml.token_type" => {
                metadata.token_types = Some(reader.i32_array(value_type, &key)?);
            }
            "tokenizer.ggml.merges" => {
                metadata.merges = Some(reader.string_array(value_type, &key)?);
            }
            "tokenizer.ggml.bos_token_id" => {
                metadata.bos = Some(reader.typed_u32(value_type, &key)?);
            }
            "tokenizer.ggml.eos_token_id" => {
                metadata.eos = Some(reader.typed_u32(value_type, &key)?);
            }
            "tokenizer.ggml.padding_token_id" => {
                metadata.pad = Some(reader.typed_u32(value_type, &key)?);
            }
            "tokenizer.ggml.add_bos_token" => {
                metadata.add_bos = Some(reader.typed_bool(value_type, &key)?);
            }
            _ => reader.skip_value(value_type)?,
        }
    }
    if alignment == 0 || !alignment.is_power_of_two() {
        return Err(format!("invalid GGUF alignment {alignment}"));
    }

    let mut tensors = Vec::with_capacity(tensor_count);
    for _ in 0..tensor_count {
        let name = reader.string()?;
        let rank = reader.u32()? as usize;
        if !(1..=4).contains(&rank) {
            return Err(format!("{name} has unsupported rank {rank}"));
        }
        let mut dimensions = Vec::with_capacity(rank);
        for _ in 0..rank {
            dimensions.push(reader.u64()?);
        }
        let source_type = reader.u32()?;
        if !matches!(source_type, GGUF_TYPE_F32 | GGUF_TYPE_Q8_0) {
            return Err(format!("{name} has unsupported type {source_type}"));
        }
        let relative_offset =
            usize::try_from(reader.u64()?).map_err(|_| format!("{name} offset is too large"))?;
        tensors.push(TensorHeader {
            name,
            dimensions,
            source_type,
            relative_offset,
        });
    }
    let data_offset = reader
        .offset
        .checked_add(alignment - 1)
        .ok_or_else(|| String::from("GGUF data alignment overflow"))?
        & !(alignment - 1);

    Ok(ParsedGguf {
        metadata,
        data_offset,
        tensors,
    })
}

fn build_tokenizer_artifact(metadata: TokenizerMetadata) -> Result<(Vec<u8>, u32, u32), String> {
    if metadata.model.as_deref() != Some("gpt2")
        || metadata.pre.as_deref() != Some("lfm2")
        || metadata.add_bos != Some(true)
    {
        return Err(format!(
            "unexpected tokenizer model={:?} pre={:?} add_bos={:?}",
            metadata.model, metadata.pre, metadata.add_bos
        ));
    }
    let encoded_tokens = metadata
        .tokens
        .ok_or_else(|| String::from("missing tokenizer tokens"))?;
    let token_types = metadata
        .token_types
        .ok_or_else(|| String::from("missing tokenizer token types"))?;
    let encoded_merges = metadata
        .merges
        .ok_or_else(|| String::from("missing tokenizer merges"))?;
    if encoded_tokens.len() != lfm25::MODEL_VOCABULARY_SIZE as usize
        || token_types.len() != encoded_tokens.len()
    {
        return Err(format!(
            "token table shape tokens={} types={}",
            encoded_tokens.len(),
            token_types.len()
        ));
    }

    let mut encoded_to_id = BTreeMap::new();
    for (token, piece) in encoded_tokens.iter().enumerate() {
        if encoded_to_id
            .insert(
                piece.as_str(),
                u32::try_from(token).map_err(|_| String::from("token id overflow"))?,
            )
            .is_some()
        {
            return Err(format!("duplicate tokenizer piece {piece:?}"));
        }
    }
    let im_start = *encoded_to_id
        .get("<|im_start|>")
        .ok_or_else(|| String::from("missing <|im_start|>"))?;
    let im_end = *encoded_to_id
        .get("<|im_end|>")
        .ok_or_else(|| String::from("missing <|im_end|>"))?;
    let tool_call_start = *encoded_to_id
        .get("<|tool_call_start|>")
        .ok_or_else(|| String::from("missing <|tool_call_start|>"))?;
    let tool_call_end = *encoded_to_id
        .get("<|tool_call_end|>")
        .ok_or_else(|| String::from("missing <|tool_call_end|>"))?;
    let decoder = gpt2_byte_decoder()?;

    let mut raw_tokens = Vec::with_capacity(encoded_tokens.len());
    for token in &encoded_tokens {
        let mut raw = Vec::with_capacity(token.len());
        for ch in token.chars() {
            raw.push(
                *decoder
                    .get(&ch)
                    .ok_or_else(|| format!("token contains unmapped GPT-2 character {ch:?}"))?,
            );
        }
        raw_tokens.push(raw);
    }

    let mut merge_records = Vec::with_capacity(encoded_merges.len());
    for (rank, merge) in encoded_merges.iter().enumerate() {
        let (left, right) = merge
            .split_once(' ')
            .ok_or_else(|| format!("merge {rank} has no separator"))?;
        let left_id = *encoded_to_id
            .get(left)
            .ok_or_else(|| format!("merge {rank} left token missing"))?;
        let right_id = *encoded_to_id
            .get(right)
            .ok_or_else(|| format!("merge {rank} right token missing"))?;
        let mut joined = String::with_capacity(left.len() + right.len());
        joined.push_str(left);
        joined.push_str(right);
        let merged_id = *encoded_to_id
            .get(joined.as_str())
            .ok_or_else(|| format!("merge {rank} output token missing"))?;
        merge_records.push((left_id, right_id, merged_id));
    }

    let bos = metadata
        .bos
        .ok_or_else(|| String::from("missing BOS id"))?;
    let eos = metadata
        .eos
        .ok_or_else(|| String::from("missing EOS id"))?;
    let pad = metadata
        .pad
        .ok_or_else(|| String::from("missing PAD id"))?;

    let mut artifact = Vec::new();
    artifact.extend_from_slice(TOKENIZER_MAGIC);
    artifact.extend_from_slice(&TOKENIZER_VERSION.to_le_bytes());
    artifact.extend_from_slice(&(raw_tokens.len() as u32).to_le_bytes());
    artifact.extend_from_slice(&(merge_records.len() as u32).to_le_bytes());
    artifact.extend_from_slice(&bos.to_le_bytes());
    artifact.extend_from_slice(&eos.to_le_bytes());
    artifact.extend_from_slice(&pad.to_le_bytes());
    artifact.extend_from_slice(&im_start.to_le_bytes());
    artifact.extend_from_slice(&im_end.to_le_bytes());
    artifact.extend_from_slice(&lfm25::PINNED_GGUF_SHA256);
    for (piece, token_type) in raw_tokens.iter().zip(token_types) {
        let token_type =
            u8::try_from(token_type).map_err(|_| String::from("token type does not fit u8"))?;
        artifact.push(token_type);
        artifact.extend_from_slice(&(piece.len() as u32).to_le_bytes());
        artifact.extend_from_slice(piece);
    }
    for (left, right, merged) in merge_records {
        artifact.extend_from_slice(&left.to_le_bytes());
        artifact.extend_from_slice(&right.to_le_bytes());
        artifact.extend_from_slice(&merged.to_le_bytes());
    }
    Ok((artifact, tool_call_start, tool_call_end))
}

fn gpt2_byte_decoder() -> Result<BTreeMap<char, u8>, String> {
    let mut bytes: Vec<u16> = (b'!'..=b'~')
        .chain(0xa1..=0xac)
        .chain(0xae..=0xff)
        .map(u16::from)
        .collect();
    let mut codepoints = bytes.clone();
    let mut extension = 0u16;
    for byte in 0u16..=255 {
        if bytes.contains(&byte) {
            continue;
        }
        bytes.push(byte);
        codepoints.push(256 + extension);
        extension += 1;
    }
    let mut decoder = BTreeMap::new();
    for (byte, codepoint) in bytes.into_iter().zip(codepoints) {
        let ch = char::from_u32(u32::from(codepoint))
            .ok_or_else(|| format!("invalid GPT-2 codepoint {codepoint}"))?;
        decoder.insert(ch, byte as u8);
    }
    Ok(decoder)
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut output = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        output.push(DIGITS[(byte >> 4) as usize] as char);
        output.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    output
}
