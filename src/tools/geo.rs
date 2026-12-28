//! Coordinates: reading and writing them, distances, and OpenStreetMap's tiles and place search.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::jobs::missing_program;

pub const AGENT: &str = "Toolshed/0.1";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    pub lat: f64,
    pub lon: f64,
}

impl Point {
    pub fn new(lat: f64, lon: f64) -> Option<Self> {
        (lat.abs() <= 90. && lon.abs() <= 180.).then_some(Self { lat, lon })
    }

    /// The place on a square world map with sides of 1, the one web maps use.
    pub fn project(self) -> (f64, f64) {
        let lat = self.lat.clamp(-85.051_128, 85.051_128).to_radians();
        ((self.lon + 180.) / 360., (1. - lat.tan().asinh() / std::f64::consts::PI) / 2.)
    }

    pub fn unproject(x: f64, y: f64) -> Self {
        Self { lat: (std::f64::consts::PI * (1. - 2. * y)).sinh().atan().to_degrees(), lon: x.rem_euclid(1.) * 360. - 180. }
    }

    /// Meters over the ground, on a sphere. Within half a percent of the real shape of the Earth.
    pub fn distance(self, other: Self) -> f64 {
        let (a, b) = (self.lat.to_radians(), other.lat.to_radians());
        let (dlat, dlon) = (b - a, (other.lon - self.lon).to_radians());
        let h = (dlat / 2.).sin().powi(2) + a.cos() * b.cos() * (dlon / 2.).sin().powi(2);
        2. * 6_371_008.8 * h.sqrt().min(1.).asin()
    }

    pub fn decimal(self) -> String {
        format!("{:.6}, {:.6}", self.lat, self.lon)
    }

    /// Every format, with its name.
    pub fn formats(self) -> Vec<(&'static str, String)> {
        let Self { lat, lon } = self;
        vec![
            ("Decimal", self.decimal()),
            ("DMS", format!("{} {}", dms(lat, 'N', 'S'), dms(lon, 'E', 'W'))),
            ("Decimal minutes", format!("{} {}", minutes(lat, 'N', 'S'), minutes(lon, 'E', 'W'))),
            ("geo: link", format!("geo:{lat:.6},{lon:.6}")),
            ("UTM", utm(self).unwrap_or_else(|| "Not defined this far north or south".into())),
            ("Plus Code", plus_code(self)),
            ("GeoJSON", format!("{{\"type\":\"Point\",\"coordinates\":[{lon:.6},{lat:.6}]}}")),
            ("Map link", format!("https://www.openstreetmap.org/?mlat={lat:.6}&mlon={lon:.6}#map=16/{lat:.6}/{lon:.6}")),
        ]
    }
}

pub fn length(meters: f64) -> String {
    match meters {
        m if m < 1000. => format!("{m:.0} m"),
        m if m < 100_000. => format!("{:.2} km", m / 1000.),
        m => format!("{} km", crate::format::thousands((m / 1000.).round() as u64)),
    }
}

fn dms(value: f64, positive: char, negative: char) -> String {
    // In tenths of a second first, so 59.96 seconds never shows as 60.
    let tenths = (value.abs() * 36_000.).round() as u64;
    let side = if value < 0. { negative } else { positive };
    format!("{}°{:02}′{:02}.{}″{side}", tenths / 36_000, tenths / 600 % 60, tenths / 10 % 60, tenths % 10)
}

fn minutes(value: f64, positive: char, negative: char) -> String {
    let parts = (value.abs() * 600_000.).round() as u64;
    let side = if value < 0. { negative } else { positive };
    format!("{}°{:02}.{:04}′{side}", parts / 600_000, parts % 600_000 / 10_000, parts % 10_000)
}

fn utm(point: Point) -> Option<String> {
    let Point { lat, lon } = point;
    if !(-80. ..=84.).contains(&lat) {
        return None;
    }
    let mut zone = ((lon + 180.) / 6.).floor() as i32 % 60 + 1;
    // Norway and Svalbard have wider zones.
    if (56. ..64.).contains(&lat) && (3. ..12.).contains(&lon) {
        zone = 32;
    }
    if lat >= 72. {
        zone = match lon {
            l if (0. ..9.).contains(&l) => 31,
            l if (9. ..21.).contains(&l) => 33,
            l if (21. ..33.).contains(&l) => 35,
            l if (33. ..42.).contains(&l) => 37,
            _ => zone,
        };
    }
    let band = b"CDEFGHJKLMNPQRSTUVWX"[(((lat + 80.) / 8.) as usize).min(19)] as char;
    // Krüger's series, good to well under a millimeter inside a zone.
    let (radius, flattening) = (6_378_137., 1. / 298.257_223_563);
    let n: f64 = flattening / (2. - flattening);
    let mean = radius / (1. + n) * (1. + n * n / 4. + n.powi(4) / 64.);
    let alpha = [n / 2. - 2. / 3. * n * n + 5. / 16. * n.powi(3), 13. / 48. * n * n - 3. / 5. * n.powi(3), 61. / 240. * n.powi(3)];
    let (phi, east_of) = (lat.to_radians(), (lon - f64::from(zone * 6 - 183)).to_radians());
    let root = 2. * n.sqrt() / (1. + n);
    let t = (phi.sin().atanh() - root * (root * phi.sin()).atanh()).sinh();
    let (xi, eta) = (t.atan2(east_of.cos()), (east_of.sin() / (1. + t * t).sqrt()).atanh());
    let (mut easting, mut northing) = (eta, xi);
    for (i, a) in alpha.iter().enumerate() {
        let k = 2. * (i + 1) as f64;
        easting += a * (k * xi).cos() * (k * eta).sinh();
        northing += a * (k * xi).sin() * (k * eta).cosh();
    }
    let easting = 500_000. + 0.9996 * mean * easting;
    let northing = 0.9996 * mean * northing + if lat < 0. { 10_000_000. } else { 0. };
    Some(format!("{zone}{band} {easting:.0} {northing:.0}"))
}

const CODE: &[u8] = b"23456789CFGHJMPQRVWX";

fn plus_code(point: Point) -> String {
    // In steps of the tenth digit, 1/8000 of a degree. The pole belongs to the last row.
    let mut lat = (((point.lat + 90.) * 8000. + 1e-6).floor() as i64).min(180 * 8000 - 1);
    let mut lon = ((point.lon + 180.) * 8000. + 1e-6).floor() as i64 % (360 * 8000);
    let mut digits = [0; 10];
    for pair in (0..5).rev() {
        digits[pair * 2] = CODE[(lat % 20) as usize];
        digits[pair * 2 + 1] = CODE[(lon % 20) as usize];
        lat /= 20;
        lon /= 20;
    }
    let text: String = digits.iter().map(|digit| *digit as char).collect();
    format!("{}+{}", &text[..8], &text[8..])
}

fn read_plus_code(text: &str) -> Option<Point> {
    let text = text.to_ascii_uppercase();
    let (head, tail) = text.split_once('+')?;
    if head.len() != 8 || tail.len() < 2 {
        return None;
    }
    let digits: Vec<i64> = head.bytes().chain(tail.bytes().take(2)).map(|c| CODE.iter().position(|d| *d == c).map(|at| at as i64)).collect::<Option<_>>()?;
    let sum = |start: usize| digits.iter().skip(start).step_by(2).fold(0, |sum, digit| sum * 20 + digit) as f64;
    Point::new((sum(0) + 0.5) / 8000. - 90., (sum(1) + 0.5) / 8000. - 180.)
}

/// Reads coordinates in the common ways to write them, and links to maps.
pub fn parse(text: &str) -> Option<Point> {
    let text = text.trim();
    if let Some(point) = read_plus_code(text) {
        return Some(point);
    }
    let number = r"([-+]?\d{1,3}(?:\.\d+)?)";
    let pair = |pattern: String| -> Option<Point> {
        let found = regex::Regex::new(&pattern).expect("a valid pattern").captures(text)?;
        Point::new(found[1].parse().ok()?, found[2].parse().ok()?)
    };
    if text.contains("://") {
        if let Some(found) = regex::Regex::new(r"mlat=([-\d.]+)&mlon=([-\d.]+)").expect("a valid pattern").captures(text) {
            return Point::new(found[1].parse().ok()?, found[2].parse().ok()?);
        }
        return pair(format!(r"!3d{number}!4d{number}"))
            .or_else(|| pair(format!(r"@{number},{number}")))
            .or_else(|| pair(format!(r"#map=\d+/{number}/{number}")))
            .or_else(|| pair(format!(r"[?&](?:q|ll|query|center|destination|coordinate)=(?:loc:)?{number}(?:,|%2C)\s*{number}")));
    }
    if let Some(point) = pair(format!(r"^(?:geo:)?\s*{number}\s*°?\s*[,;\s]\s*{number}\s*°?(?:[;?].*)?$")) {
        return Some(point);
    }
    // Degrees with a letter for the side, and maybe minutes and seconds.
    let part = r#"(\d{1,3}(?:\.\d+)?)\s*[°º]?\s*(?:(\d{1,2}(?:\.\d+)?)\s*['′’]\s*)?(?:(\d{1,2}(?:\.\d+)?)\s*(?:["″”]|''|′′)\s*)?"#;
    let found = regex::Regex::new(&format!(r"(?i)^{part}([NS])\s*[,;]?\s*{part}([EWO])$")).expect("a valid pattern").captures(text)?;
    let value = |at: usize| -> Option<f64> {
        let get = |i: usize| found.get(at + i).map_or(Some(0.), |part| part.as_str().parse::<f64>().ok());
        let (degrees, minutes, seconds) = (get(0)?, get(1)?, get(2)?);
        if minutes >= 60. || seconds >= 60. {
            return None;
        }
        let side = found[at + 3].to_ascii_uppercase();
        Some((degrees + minutes / 60. + seconds / 3600.) * if matches!(side.as_str(), "S" | "W" | "O") { -1. } else { 1. })
    };
    Point::new(value(1)?, value(5)?)
}

// Online

fn curl() -> Command {
    let mut cmd = Command::new("curl");
    // Its own settings file could add names or cookies.
    cmd.args(["-q", "--silent", "--show-error", "--proto", "=https", "--user-agent", AGENT, "--connect-timeout", "10"]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd
}

/// Asks OpenStreetMap's place search, at most once a second as its rules want.
fn nominatim(path: &str, pairs: &[(&str, &str)]) -> Result<Value> {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(wait) = last.and_then(|last| Duration::from_millis(1100).checked_sub(last.elapsed())) {
        std::thread::sleep(wait);
    }
    let url = url::Url::parse_with_params(&format!("https://nominatim.openstreetmap.org/{path}?format=jsonv2"), pairs)?;
    let out = curl().args(["--fail", "--max-time", "20"]).arg(url.as_str()).output().map_err(|err| missing_program("curl", err));
    *last = Some(Instant::now());
    let out = out?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        bail!("The place search failed: {}", why.trim().trim_start_matches("curl: "));
    }
    serde_json::from_slice(&out.stdout).context("The place search sent something unreadable")
}

#[derive(Clone, Debug)]
pub struct Place {
    pub name: String,
    pub point: Point,
}

fn place(value: &Value) -> Option<Place> {
    let number = |key: &str| value[key].as_str().and_then(|text| text.parse().ok()).or_else(|| value[key].as_f64());
    Some(Place { name: value["display_name"].as_str()?.to_string(), point: Point::new(number("lat")?, number("lon")?)? })
}

pub fn search(query: &str, limit: u8) -> Result<Vec<Place>> {
    let found = nominatim("search", &[("q", query), ("limit", &limit.to_string())])?;
    Ok(found.as_array().map(|places| places.iter().filter_map(place).collect()).unwrap_or_default())
}

pub fn address(point: Point) -> Result<Option<Place>> {
    let found = nominatim("reverse", &[("lat", &format!("{:.6}", point.lat)), ("lon", &format!("{:.6}", point.lon))])?;
    Ok(place(&found))
}

/// Zoom, column and row.
pub type Tile = (u8, u32, u32);

/// OpenStreetMap asks for at least a week before looking for a newer tile.
const FRESH: Duration = Duration::from_secs(7 * 24 * 3600);

fn tile_path((z, x, y): Tile) -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join(format!("toolshed/tiles/{z}/{x}/{y}.png")))
}

/// A tile from the disk, and whether it is time to look for a newer one.
pub fn cached_tile(tile: Tile) -> Option<(PathBuf, bool)> {
    let path = tile_path(tile)?;
    let age = SystemTime::now().duration_since(path.metadata().ok()?.modified().ok()?).unwrap_or_default();
    Some((path, age > FRESH))
}

/// Removes tiles nobody looked for in two months.
pub fn prune_tiles() {
    let Some(folder) = dirs::cache_dir().map(|cache| cache.join("toolshed/tiles")) else { return };
    for entry in walkdir::WalkDir::new(folder).into_iter().flatten().filter(|entry| entry.file_type().is_file()) {
        let old = entry.metadata().ok().and_then(|meta| meta.modified().ok()).and_then(|when| when.elapsed().ok()).is_some_and(|age| age > FRESH * 8);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// A download of tiles that ends when this is dropped.
pub struct Download(Child);

impl Drop for Download {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Fetches tiles over one connection. `on_tile` gets each one that is saved, on another thread.
pub fn fetch_tiles(tiles: &[Tile], on_tile: impl Fn(Tile, PathBuf) + Send + 'static, on_end: impl FnOnce(Result<()>) + Send + 'static) -> Result<Download> {
    let staging = tempfile::tempdir()?;
    let mut config = String::new();
    for (i, (z, x, y)) in tiles.iter().enumerate() {
        config += &format!("url = \"https://tile.openstreetmap.org/{z}/{x}/{y}.png\"\noutput = \"{}\"\n", staged(staging.path(), i).display());
    }
    let mut child = curl()
        .args(["--fail", "--parallel", "--parallel-max", "2", "--max-time", "60", "--write-out", "%{urlnum} %{http_code}\\n", "--config", "-"])
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|err| missing_program("curl", err))?;
    child.stdin.take().expect("stdin is piped").write_all(config.as_bytes())?;
    let (stdout, mut stderr) = (child.stdout.take().expect("stdout is piped"), child.stderr.take().expect("stderr is piped"));
    let tiles = tiles.to_vec();
    std::thread::spawn(move || {
        let mut saved = 0;
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let Some((n, "200")) = line.split_once(' ') else { continue };
            let Some((i, tile)) = n.parse::<usize>().ok().and_then(|i| Some((i, *tiles.get(i)?))) else { continue };
            if let Some(path) = keep(&staged(staging.path(), i), tile) {
                saved += 1;
                on_tile(tile, path);
            }
        }
        let mut why = String::new();
        let _ = std::io::Read::read_to_string(&mut stderr, &mut why);
        let first = why.lines().next().unwrap_or("").split_once(") ").map_or("no connection", |(_, why)| why).to_string();
        on_end(if saved == tiles.len() { Ok(()) } else { Err(anyhow!("Some of the map could not be loaded: {first}")) });
    });
    Ok(Download(child))
}

fn staged(folder: &Path, i: usize) -> PathBuf {
    folder.join(format!("{i}.png"))
}

fn keep(from: &Path, tile: Tile) -> Option<PathBuf> {
    let path = tile_path(tile)?;
    std::fs::create_dir_all(path.parent()?).ok()?;
    let part = path.with_extension("part");
    std::fs::copy(from, &part).ok()?;
    std::fs::rename(part, &path).ok()?;
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_formats() {
        let eiffel = Point::new(48.858_222, 2.2945).unwrap();
        assert_eq!(utm(eiffel).unwrap(), "31U 448252 5411935");
        assert_eq!(utm(Point::new(-33.856_784, 151.215_297).unwrap()).unwrap(), "56H 334900 6252291");
        // From the Open Location Code test data.
        assert_eq!(plus_code(Point::new(47.000_062_5, 8.000_062_5).unwrap()), "8FVC2222+22");
        assert_eq!(plus_code(Point::new(20.370_062_5, 2.782_187_5).unwrap()), "7FG49QCJ+2V");
        assert_eq!(dms(-0.999_999_9, 'N', 'S'), "1°00′00.0″S");
    }

    #[test]
    fn reads_what_it_writes() {
        let point = Point::new(-37.819_722, 122.478_611).unwrap();
        for (name, text) in point.formats().into_iter().filter(|(name, _)| !matches!(*name, "UTM" | "GeoJSON")) {
            let back = parse(&text).unwrap_or_else(|| panic!("{name}: {text}"));
            assert!(back.distance(point) < 20., "{name}: {text} → {back:?}");
        }
        for text in ["37.8197, -122.4786", "https://www.google.com/maps/@37.8197,-122.4786,15z", "37°49'10.9\"N 122°28'43\"W", "https://maps.apple.com/?ll=37.8197,-122.4786"] {
            assert!(parse(text).unwrap().distance(Point { lat: 37.8197, lon: -122.4786 }) < 20., "{text}");
        }
        for text in ["Madrid", "12", "91, 0", "10 Downing Street", "37°70′N 1°E"] {
            assert_eq!(parse(text), None, "{text}");
        }
    }
}
