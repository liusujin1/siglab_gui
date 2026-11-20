use crate::session;
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
};
use vna_core::{ground::RealCurve, Error, Result};

pub const MAX_POINTS: usize = 4096;
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const HEADER: &str = "frequency_hz,value_db";

pub fn validate(points: &RealCurve) -> Result<()> {
    points.validate()?;
    if !(2..=MAX_POINTS).contains(&points.x.len()) || points.x[0] <= 0. {
        return Err(Error::Invalid("需要 2 到 4096 个频率为正的控制点".into()));
    }
    Ok(())
}

pub fn parse(text: &str) -> Result<RealCurve> {
    if text.len() as u64 > MAX_FILE_BYTES {
        return Err(Error::Invalid("控制点文本超过 1 MiB".into()));
    }
    let mut pairs = Vec::new();
    let mut first_row = true;
    for (index, line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let fields: Vec<_> = if line.contains([',', '，', ';', '\t']) {
            line.split([',', '，', ';', '\t']).map(str::trim).collect()
        } else {
            line.split_whitespace().collect()
        };
        if std::mem::replace(&mut first_row, false) && fields == ["frequency_hz", "value_db"] {
            continue;
        }
        let invalid = || Error::Invalid(format!("第 {} 行应包含正频率和有限的 dB 值", index + 1));
        let [frequency, db] = fields.as_slice() else {
            return Err(invalid());
        };
        let frequency = frequency.parse::<f64>().map_err(|_| invalid())?;
        let db = db.parse::<f64>().map_err(|_| invalid())?;
        if !frequency.is_finite() || frequency <= 0. || !db.is_finite() {
            return Err(invalid());
        }
        pairs.push((frequency, db));
        if pairs.len() > MAX_POINTS {
            return Err(Error::Invalid("控制点数量超过 4096".into()));
        }
    }
    pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
    if pairs.windows(2).any(|pair| pair[0].0 == pair[1].0) {
        return Err(Error::Invalid("控制点包含重复频率，请合并后再计算".into()));
    }
    let (x, y) = pairs.into_iter().unzip();
    let points = RealCurve { x, y };
    validate(&points)?;
    Ok(points)
}

pub fn text(points: &RealCurve) -> Result<String> {
    validate(points)?;
    let mut text = format!("{HEADER}\r\n");
    for (frequency, db) in points.x.iter().zip(&points.y) {
        text.push_str(&format!("{frequency},{db}\r\n"));
    }
    Ok(text)
}

pub fn load(path: &Path) -> Result<RealCurve> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(Error::Invalid("控制点文件超过 1 MiB".into()));
    }
    parse(
        std::str::from_utf8(&bytes)
            .map_err(|_| Error::Invalid("控制点文件需要 UTF-8 编码".into()))?,
    )
}

pub fn save(path: &Path, points: &RealCurve) -> Result<()> {
    let text = text(points)?;
    session::atomic_write(path, |file| {
        file.write_all(b"\xef\xbb\xbf")?;
        file.write_all(text.as_bytes())?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn python_csv_and_tabular_paste_preserve_samples_and_reject_invalid_values() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("控制点.csv");
        let input = "\u{feff}frequency_hz,value_db\n100,3.1415926535897931\n10.25\t-6.125\n";
        let points = parse(input).unwrap();
        assert_eq!(points.x, [10.25, 100.]);
        assert_eq!(points.y, [-6.125, std::f64::consts::PI]);
        save(&path, &points).unwrap();
        assert!(std::fs::read(&path)
            .unwrap()
            .starts_with(b"\xef\xbb\xbffrequency_hz,value_db"));
        assert_eq!(load(&path).unwrap().y, points.y);
        assert!(parse("10,1\n10,2").is_err());
        assert!(parse("10,,2\n20,3").is_err());
        assert!(parse("10,NaN\n20,3").is_err());
        assert!(save(
            &path,
            &RealCurve {
                x: vec![0., 1.],
                y: vec![0., 1.]
            }
        )
        .is_err());
        assert_eq!(load(&path).unwrap().x, points.x);
    }
}
