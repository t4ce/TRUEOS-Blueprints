//! Varbuilder for Loading gguf files
//!
//! VarBuilder is a utility to store quantized tensors from a [GGUF model file](https://huggingface.co/docs/hub/gguf).
//! These tensors can be loaded from disk using `from_gguf` or from an in-memory
//! buffer using `from_gguf_buffer`.

use candle::quantized::QTensor;
use candle::{Device, Result, Shape};
use std::sync::Arc;

// VarBuilder specialized for QTensors
#[derive(Clone)]
pub struct VarBuilder {
    data: Arc<std::collections::HashMap<String, Arc<QTensor>>>,
    path: Vec<String>,
    device: Device,
}

impl VarBuilder {
    pub fn from_gguf<P: AsRef<std::path::Path>>(p: P, device: &Device) -> Result<Self> {
        let mut file = std::fs::File::open(p)?;
        Self::from_gguf_reader(&mut file, device)
    }

    pub fn from_gguf_reader<R: std::io::Read + std::io::Seek>(
        reader: &mut R,
        device: &Device,
    ) -> Result<Self> {
        Self::from_gguf_reader_with_progress(reader, device, |_, _, _| {})
    }

    pub fn from_gguf_reader_with_progress<R, F>(
        reader: &mut R,
        device: &Device,
        mut on_tensor: F,
    ) -> Result<Self>
    where
        R: std::io::Read + std::io::Seek,
        F: FnMut(usize, usize, u64),
    {
        let content = candle::quantized::gguf_file::Content::read(reader)?;
        let mut entries: Vec<(&String, u64, u64)> = content
            .tensor_infos
            .iter()
            .map(|(name, info)| {
                let elems = info.shape.elem_count();
                let block = info.ggml_dtype.block_size();
                let bytes = (elems / block * info.ggml_dtype.type_size()) as u64;
                (name, info.offset, bytes)
            })
            .collect();
        entries.sort_unstable_by_key(|(_, offset, _)| *offset);
        let total = entries.len();
        let mut loaded_bytes = 0u64;
        let mut data = std::collections::HashMap::with_capacity(total);
        for (idx, (tensor_name, _, bytes)) in entries.into_iter().enumerate() {
            let tensor = content.tensor(reader, tensor_name, device)?;
            data.insert(tensor_name.to_string(), Arc::new(tensor));
            loaded_bytes = loaded_bytes.saturating_add(bytes);
            on_tensor(idx + 1, total, loaded_bytes);
        }
        Ok(Self {
            data: Arc::new(data),
            path: Vec::new(),
            device: device.clone(),
        })
    }

    pub fn from_gguf_buffer(buffer: &[u8], device: &Device) -> Result<Self> {
        let mut cursor = std::io::Cursor::new(buffer);
        Self::from_gguf_reader(&mut cursor, device)
    }

    pub fn pp<S: ToString>(&self, s: S) -> Self {
        let mut path = self.path.clone();
        path.push(s.to_string());
        Self {
            data: self.data.clone(),
            path,
            device: self.device.clone(),
        }
    }

    fn path(&self, tensor_name: &str) -> String {
        if self.path.is_empty() {
            tensor_name.to_string()
        } else {
            [&self.path.join("."), tensor_name].join(".")
        }
    }

    pub fn get<S: Into<Shape>>(&self, s: S, name: &str) -> Result<Arc<QTensor>> {
        let path = self.path(name);
        match self.data.get(&path) {
            None => {
                candle::bail!("cannot find tensor {path}")
            }
            Some(qtensor) => {
                let shape = s.into();
                if qtensor.shape() != &shape {
                    candle::bail!(
                        "shape mismatch for {name}, got {:?}, expected {shape:?}",
                        qtensor.shape()
                    )
                }
                Ok(qtensor.clone())
            }
        }
    }

    pub fn get_no_shape(&self, name: &str) -> Result<Arc<QTensor>> {
        let path = self.path(name);
        match self.data.get(&path) {
            None => {
                candle::bail!("cannot find tensor {name}")
            }
            Some(qtensor) => Ok(qtensor.clone()),
        }
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.data.contains_key(key)
    }
}
