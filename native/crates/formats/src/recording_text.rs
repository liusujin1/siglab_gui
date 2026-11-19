use std::{
    collections::VecDeque,
    fs::File,
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{atomic::{AtomicBool, Ordering}, Mutex},
    time::SystemTime,
};
use vna_core::{Error,Result};

struct CheckedReader {
    inner:Box<dyn Read+Send>,hash:crc32fast::Hasher,count:u64,size:u64,crc:u32,
}
impl Read for CheckedReader {
    fn read(&mut self,buffer:&mut[u8])->io::Result<usize> {
        if buffer.is_empty(){return Ok(0);}
        let n=self.inner.read(buffer)?;
        self.hash.update(&buffer[..n]);self.count+=n as u64;
        if self.count>self.size||(n==0&&(self.count!=self.size||self.hash.clone().finalize()!=self.crc)) {
            return Err(io::Error::new(io::ErrorKind::InvalidData,"Recording ZIP size/CRC mismatch"));
        }
        Ok(n)
    }
}
enum TextInput {
    Plain(File),
    Compressed(Box<dyn Read + Send>),
}
impl Read for TextInput {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        match self { Self::Plain(file) => file.read(buffer), Self::Compressed(reader) => reader.read(buffer) }
    }
}
impl Seek for TextInput {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        match self {
            Self::Plain(file) => file.seek(position),
            Self::Compressed(_) => Err(io::Error::new(io::ErrorKind::Unsupported, "Compressed recording cannot seek")),
        }
    }
}
fn open(path:&Path)->Result<TextInput> {
    let file=File::open(path)?;
    match path.extension().and_then(|s|s.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "gz"=>Ok(TextInput::Compressed(Box::new(flate2::read::MultiGzDecoder::new(file)))),
        "zip"=>{
            let mut archive=zip::ZipArchive::new(file).map_err(crate::format_error)?;
            let mut members=vec![];
            for i in 0..archive.len() {
                let entry=archive.by_index(i).map_err(crate::format_error)?;
                if !entry.is_dir()&&entry.name().to_ascii_lowercase().ends_with(".dat"){members.push(i);}
            }
            if members.len()!=1 {return Err(Error::Invalid("Recording ZIP must contain exactly one DAT segment".into()));}
            let entry=archive.by_index(members[0]).map_err(crate::format_error)?;
            let offset=entry.data_start();let compressed=entry.compressed_size();
            let size=entry.size();let crc=entry.crc32();let method=entry.compression();drop(entry);
            let mut file=archive.into_inner();file.seek(SeekFrom::Start(offset))?;
            let input=file.take(compressed);
            let inner:Box<dyn Read+Send>=match method {
                zip::CompressionMethod::Stored=>Box::new(input),
                zip::CompressionMethod::Deflated=>Box::new(flate2::read::DeflateDecoder::new(input)),
                _=>return Err(Error::Invalid("Unsupported recording ZIP compression".into())),
            };
            Ok(TextInput::Compressed(Box::new(CheckedReader{inner,hash:crc32fast::Hasher::new(),count:0,size,crc})))
        }
        _=>Ok(TextInput::Plain(file)),
    }
}

pub(crate) struct TextReader {
    reader:Input,columns:usize,values:Vec<usize>,time:usize,unix:Option<usize>,
    line:String,
    index_key: Option<IndexKey>,
    segment_start: u64,
}

const MAGIC: &str = "# Python VNA continuous DAT";
type Input = BufReader<TextInput>;
const CHECKPOINT_INTERVAL: u64 = 4096;
const MAX_INDEX_FILES: usize = 32;
const MAX_CHECKPOINTS: usize = 8192;

#[derive(Clone, PartialEq)]
struct IndexKey {
    path: PathBuf,
    length: u64,
    modified: SystemTime,
    data_offset: u64,
    channels: Vec<String>,
    start: u64,
    rate_bits: u64,
}

struct Index {
    key: IndexKey,
    offsets: Vec<(u64, u64)>,
    total_samples: Option<u64>,
}

static INDEX: Mutex<VecDeque<Index>> = Mutex::new(VecDeque::new());

fn cached_offset(key: &IndexKey, target: u64) -> (u64, u64) {
    let mut cache = INDEX.lock().unwrap_or_else(|poison| poison.into_inner());
    let Some(index) = cache.iter().position(|index| index.key == *key) else { return (0, key.data_offset) };
    let entry = cache.remove(index).unwrap();
    let position = entry.offsets.partition_point(|&(row, _)| row <= target);
    let checkpoint = position.checked_sub(1).map_or((0, key.data_offset), |index| entry.offsets[index]);
    cache.push_back(entry);
    checkpoint
}

fn update_index(cache: &mut VecDeque<Index>, key: &IndexKey) -> usize {
    let index = cache.iter().position(|index| index.key == *key);
    if let Some(index) = index {
        let entry = cache.remove(index).unwrap();
        cache.push_back(entry);
    } else {
        cache.retain(|entry| entry.key.path != key.path);
        if cache.len() == MAX_INDEX_FILES { cache.pop_front(); }
        cache.push_back(Index { key: key.clone(), offsets: Vec::new(), total_samples: None });
    }
    cache.len() - 1
}

fn remember_offset(key: &IndexKey, row: u64, offset: u64) {
    let mut cache = INDEX.lock().unwrap_or_else(|poison| poison.into_inner());
    let index = update_index(&mut cache, key);
    let entry = &mut cache[index];
    match entry.offsets.binary_search_by_key(&row, |&(row, _)| row) {
        Ok(index) => entry.offsets[index].1 = offset,
        Err(index) if entry.offsets.len() < MAX_CHECKPOINTS => entry.offsets.insert(index, (row, offset)),
        Err(_) => {}
    }
}

fn index_key(path: &Path, reader: &mut Input, channels: &[String], rate: f64, start: u64) -> Result<Option<IndexKey>> {
    let TextInput::Plain(file) = reader.get_ref() else { return Ok(None); };
    let metadata = file.metadata()?;
    let Ok(modified) = metadata.modified() else { return Ok(None); };
    Ok(Some(IndexKey {
        path: path.canonicalize()?, length: metadata.len(), modified, data_offset: reader.stream_position()?,
        channels: channels.to_vec(), start, rate_bits: rate.to_bits(),
    }))
}

fn preamble(path: &Path) -> Result<Option<(Input, Option<serde_json::Value>, String)>> {
        let mut reader=BufReader::with_capacity(256*1024,open(path)?);
        let mut line=String::new();
        let prefix = reader.fill_buf()?;
        if !prefix.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(prefix).starts_with(MAGIC.as_bytes()) {
            return Ok(None);
        }
        reader.read_line(&mut line)?;
        if line.trim_start_matches('\u{feff}').trim() != MAGIC { return Ok(None); }
        let mut header:Option<serde_json::Value>=None;
        loop {
            line.clear();
            if reader.read_line(&mut line)?==0 {return Err(Error::Invalid("Missing recording text columns".into()));}
            let value=line.trim();
            if let Some(json)=value.strip_prefix("# header_json=") {header=Some(serde_json::from_str(json)?);}
            if !value.is_empty()&&!value.starts_with('#'){break;}
        }
        Ok(Some((reader, header, line)))
}

pub(crate) fn is_recording(path: &Path) -> Result<bool> {
    let mut input = BufReader::new(open(path)?);
    let prefix = input.fill_buf()?;
    Ok(prefix.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(prefix).starts_with(MAGIC.as_bytes()))
}

pub(crate) struct Standalone {
    pub session: vna_core::SessionConfig,
    pub channels: Vec<String>,
    pub rate: f64,
    pub origin: u64,
    pub samples: u64,
    pub provenance: std::collections::BTreeMap<String, serde_json::Value>,
}

pub(crate) fn standalone(path: &Path, cancel: &std::sync::atomic::AtomicBool) -> Result<Standalone> {
    let (mut reader, header, _) = preamble(path)?
        .ok_or_else(|| Error::Invalid("文件不是连续记录 DAT 分段".into()))?;
    let header = header.ok_or_else(|| Error::Invalid("独立记录分段缺少 header_json".into()))?;
    let session: vna_core::SessionConfig = serde_json::from_value(header["session"].clone())?;
    let channels: Vec<String> = serde_json::from_value(header["channel_names"].clone())?;
    let rate = header["sample_rate"].as_f64().filter(|rate| rate.is_finite() && *rate > 0.)
        .ok_or_else(|| Error::Invalid("独立记录分段的采样率无效".into()))?;
    if channels.is_empty() || channels.len() > 256 {
        return Err(Error::Invalid("独立记录分段的通道数无效".into()));
    }
    let origin = header["segment_start_sample"].as_u64().unwrap_or(0);
    let mut provenance = crate::recording::recording_provenance(|key| header["daq_provenance"].get(key));
    if provenance.contains_key("startup_zero_prefix") {
        // The first DAT header can precede the end of the leading zero run.
        // Use the finalized marker only for a matching segment in the adjacent manifest.
        let sidecar = (|| {
            let path_name = path.file_name()?.to_str()?;
            let manifest_path = path.parent()?.join("manifest.json");
            let text = std::fs::read_to_string(manifest_path).ok()?;
            let manifest: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
            if manifest["format"] != "python_vna_continuous_manifest" || manifest["format_version"] != 1
                || manifest["channel_names"] != header["channel_names"] || manifest["sample_rate"].as_f64() != Some(rate) {
                return None;
            }
            if !manifest["segments"].as_array()?.iter().chain(manifest.get("active_segment")).any(|segment| {
                (segment["path"].as_str() == Some(path_name) || segment["raw_path"].as_str() == Some(path_name))
                    && header["start_unix_ns"].as_u64().is_some()
                    && segment["start_unix_ns"] == header["start_unix_ns"]
                    && segment["segment_start_sample"].as_u64().map_or(true, |start| start == origin)
            }) { return None; }
            let prefix = manifest["daq_provenance"].get("startup_zero_prefix")?;
            (prefix["policy"] == vna_core::dc_stream::STARTUP_ZERO_POLICY
                && prefix["complete"] == true && prefix["samples"].is_u64()).then(|| prefix.clone())
        })();
        if let Some(prefix) = sidecar { provenance.insert("startup_zero_prefix".into(), prefix); }
    }
    let key = index_key(path, &mut reader, &channels, rate, origin)?;
    if let Some(key) = &key {
        if let Some(samples) = INDEX.lock().unwrap_or_else(|poison| poison.into_inner()).iter()
            .find(|entry| entry.key == *key).and_then(|entry| entry.total_samples) {
            return Ok(Standalone { session, channels, rate, origin, samples, provenance });
        }
    }
    let mut samples = 0u64;
    let mut row = Vec::new();
    loop {
        if samples % 4096 == 0 && cancel.load(Ordering::Relaxed) {
            return Err(Error::Invalid("已取消分段读取".into()));
        }
        row.clear();
        if reader.read_until(b'\n', &mut row)? == 0 { break; }
        if row.iter().all(u8::is_ascii_whitespace) { continue; }
        samples += 1;
    }
    if origin.checked_add(samples).is_none() {
        return Err(Error::Invalid("独立记录样本位置溢出".into()));
    }
    if let Some(key) = &key {
        if std::fs::metadata(path).ok().is_some_and(|metadata| {
            metadata.len() == key.length && metadata.modified().ok() == Some(key.modified)
        }) {
            let mut cache = INDEX.lock().unwrap_or_else(|poison| poison.into_inner());
            let index = update_index(&mut cache, key);
            cache[index].total_samples = Some(samples);
        }
    }
    Ok(Standalone { session, channels, rate, origin, samples, provenance })
}

impl TextReader {
    pub fn open(path:&Path,channels:&[String],rate:f64,start:u64)->Result<Self> {
        let (mut reader, header, line) = preamble(path)?
            .ok_or_else(|| Error::Invalid("Not a PythonVNA continuous DAT segment".into()))?;
        if let Some(header)=header {
            if header["sample_rate"].as_f64().map_or(false,|fs|fs!=rate)
                ||header["segment_start_sample"].as_u64().map_or(false,|value|value!=start)
                ||header["channel_names"].as_array().map_or(false,|names|names.iter().filter_map(|v|v.as_str()).ne(channels.iter().map(String::as_str))) {
                return Err(Error::Invalid("Recording text header differs from its manifest".into()));
            }
        }
        let columns:Vec<_>=line.trim_end().split('\t').collect();
        let find=|name:&str|->Result<usize>{
            let indices:Vec<_>=columns.iter().enumerate().filter(|(_,v)|**v==name).map(|(i,_)|i).collect();
            if indices.len()!=1{return Err(Error::Invalid(format!("Missing or duplicate recording column: {name}")));}Ok(indices[0])
        };
        let values=channels.iter().map(|name|find(name)).collect::<Result<Vec<_>>>()?;
        let time=find("time_s")?;
        let unix=columns.iter().position(|name|*name=="unix_ns");
        let count=columns.len();
        let index_key = index_key(path, &mut reader, channels, rate, start)?;
        Ok(Self{reader,columns:count,values,time,unix,line:String::new(),index_key,segment_start:start})
    }
    pub fn skip(&mut self, target: u64, rate: f64, cancel: &AtomicBool) -> Result<()> {
        if target == 0 { return Ok(()); }
        let row = if let Some(key) = &self.index_key {
            let (row, offset) = cached_offset(key, target);
            if row != 0 { self.reader.seek(SeekFrom::Start(offset))?; }
            row
        } else { 0 };
        if cancel.load(Ordering::Relaxed) { return Err(Error::Invalid("已取消文本记录定位".into())); }
        for skipped in row..target {
            if skipped % 1024 == 0 && cancel.load(Ordering::Relaxed) {
                return Err(Error::Invalid("已取消文本记录定位".into()));
            }
            self.read_row(self.segment_start + skipped, rate)?;
        }
        Ok(())
    }

    pub fn read_row(&mut self,sample:u64,rate:f64)->Result<(Vec<f64>,Option<u64>)> {
        self.line.clear();
        if self.reader.read_line(&mut self.line)?==0 {return Err(Error::Invalid("Truncated recording text segment".into()));}
        let fields:Vec<_>=self.line.trim_end_matches(['\r','\n']).split('\t').collect();
        if fields.len()!=self.columns{return Err(Error::Invalid(format!("Recording column count changed at sample {sample}")));}
        let elapsed:f64=fields[self.time].parse().map_err(crate::format_error)?;
        if !elapsed.is_finite()||(elapsed*rate-sample as f64).abs()>0.01 {
            return Err(Error::Invalid(format!("Recording sample/time gap at sample {sample}")));
        }
        let values=self.values.iter().map(|&i|->Result<f64>{
            let value:f64=fields[i].parse().map_err(crate::format_error)?;
            if !value.is_finite(){return Err(Error::Invalid(format!("Nonfinite recording value at sample {sample}")));}Ok(value)
        }).collect::<Result<_>>()?;
        let unix=self.unix.map(|i|fields[i].parse::<u64>().map_err(crate::format_error)).transpose()?;
        if let Some(key) = &self.index_key {
            let row = sample.checked_sub(self.segment_start).and_then(|index| index.checked_add(1));
            if let Some(row) = row.filter(|row| row % CHECKPOINT_INTERVAL == 0) {
                let offset = self.reader.stream_position()?;
                remember_offset(key, row, offset);
            }
        }
        Ok((values,unix))
    }
    pub fn finish(&mut self)->Result<()> {
        loop {
            self.line.clear();
            if self.reader.read_line(&mut self.line)?==0{break;}
            if !self.line.trim().is_empty(){return Err(Error::Invalid("Recording text contains undeclared extra samples".into()));}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_text_seek_uses_validated_offsets_and_rejects_changed_source() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("record.dat");
        let header = serde_json::json!({
            "session": vna_core::SessionConfig::default(), "channel_names": ["ai0"], "sample_rate": 1.,
        });
        let mut source = format!("# Python VNA continuous DAT\n# header_json={header}\ntime_s\tunix_ns\tai0\n");
        use std::fmt::Write;
        for sample in 0..9000 {
            writeln!(source, "{sample}\t{}\t{}", 1_000_000 + sample, sample * 2).unwrap();
        }
        std::fs::write(&path, &source).unwrap();
        let channels = vec!["ai0".into()];
        let cancel = AtomicBool::new(false);
        assert_eq!(standalone(&path, &cancel).unwrap().samples, 9000);
        let mut scan = TextReader::open(&path, &channels, 1., 0).unwrap();
        scan.skip(8500, 1., &cancel).unwrap();
        assert_eq!(scan.read_row(8500, 1.).unwrap(), (vec![17000.], Some(1_008_500)));
        drop(scan);
        let mut reopened = TextReader::open(&path, &channels, 1., 0).unwrap();
        let key = reopened.index_key.as_ref().unwrap();
        assert!(INDEX.lock().unwrap().iter().any(|entry| entry.key == *key && entry.total_samples == Some(9000)));
        let (row, offset) = cached_offset(key, 8500);
        assert_eq!(row, 8192);
        assert!(offset > key.data_offset);
        reopened.skip(8500, 1., &cancel).unwrap();
        assert_eq!(reopened.read_row(8500, 1.).unwrap(), (vec![17000.], Some(1_008_500)));
        drop(reopened);

        source = source.replacen("0\t1000000\t0", "0\t1000000\tinvalid", 1);
        std::fs::write(&path, &source).unwrap();
        let mut changed = TextReader::open(&path, &channels, 1., 0).unwrap();
        assert_eq!(cached_offset(changed.index_key.as_ref().unwrap(), 8500).0, 0);
        assert!(changed.skip(8500, 1., &cancel).is_err());
    }
}
