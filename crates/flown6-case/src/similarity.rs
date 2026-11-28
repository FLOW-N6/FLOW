//! Similarity index (ADR 0019): search over PDQ hashes, stacks of nearly identical images and matching
//! of PDQ lists.
//!
//! Search goes up to distance 31 via a multi-index: the hash is split into 16 words of 16 bits.
//! If two hashes are at most 31 bits apart, at least one word differs
//! in at most one bit (16 × 2 = 32 > 31). Candidates are thus all entries that are equal in one
//! word or differ by one bit; the search then checks their full distance.
//!
//! The search finds rotated and mirrored copies via the eight variants of the searched image.
//!
//! Hashes come from the case file (`perceptual`, schema 7, computed during the run) and – for older
//! case files – from the sidecar (`notes.perceptual`, computed later in the viewer).

use crate::Result;
use crate::lists::{Entry, FileHit};
use crate::pdq::{self, COLOR_NORMAL, COLOR_STRICT, MIN_QUALITY, NORMAL, SIMILAR, STRICT};
use rusqlite::Connection;
use std::collections::HashMap;

/// Table in the sidecar for hashes computed later (same columns as in the case file).
pub(crate) const SIDECAR_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS perceptual (
  sha256 TEXT PRIMARY KEY,
  pdq TEXT NOT NULL,
  dihedral TEXT NOT NULL,
  quality INTEGER NOT NULL,
  color BLOB NOT NULL
);
CREATE TABLE IF NOT EXISTS perceptual_failed (sha256 TEXT PRIMARY KEY, reason TEXT NOT NULL);
"#;

/// An image in the index.
#[derive(Debug, Clone)]
pub struct Image {
    pub sha256: String,
    /// The eight variants; `[0]` is the original.
    pub variants: [[u64; 4]; 8],
    pub quality: u8,
    pub color: Vec<u8>,
}

fn table_exists(c: &Connection, schema: &str, table: &str) -> bool {
    crate::table_exists(c, schema, table).unwrap_or(false)
}

fn schema_attached(c: &Connection, schema: &str) -> bool {
    c.prepare("SELECT name FROM pragma_database_list")
        .and_then(|mut st| {
            st.query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()
        })
        .map(|v| v.iter().any(|n| n == schema))
        .unwrap_or(false)
}

/// Loads all hashes: from the case file and, where there is none, from the attached sidecar
/// (`notes`). Invalid rows are skipped.
pub fn load(c: &Connection) -> Result<Vec<Image>> {
    let mut out: HashMap<String, Image> = HashMap::new();
    let mut sources = vec![];
    if schema_attached(c, "notes") && table_exists(c, "notes", "perceptual") {
        sources.push("notes.perceptual");
    }
    if table_exists(c, "main", "perceptual") {
        sources.push("main.perceptual");
    }
    // Later sources overwrite earlier ones: the case file wins.
    for t in sources {
        let mut st = c.prepare(&format!("SELECT sha256, dihedral, quality, color FROM {t}"))?;
        let mut rows = st.query([])?;
        while let Some(r) = rows.next()? {
            let sha: String = r.get(0)?;
            let dihedral: String = r.get(1)?;
            let q: i64 = r.get(2)?;
            let color: Vec<u8> = r.get(3)?;
            let mut variants = [[0u64; 4]; 8];
            let mut ok = true;
            let mut n = 0;
            for (i, h) in dihedral.split(',').enumerate() {
                match (i < 8).then(|| pdq::words(h)).flatten() {
                    Some(w) => variants[i] = w,
                    None => ok = false,
                }
                n += 1;
            }
            if ok && n == 8 {
                out.insert(
                    sha.clone(),
                    Image {
                        sha256: sha,
                        variants,
                        quality: q.clamp(0, 100) as u8,
                        color,
                    },
                );
            }
        }
    }
    let mut v: Vec<Image> = out.into_values().collect();
    v.sort_by(|a, b| a.sha256.cmp(&b.sha256));
    Ok(v)
}

/// Multi-index over 16 words of 16 bits; complete up to distance 31.
pub struct PdqIndex {
    hashes: Vec<[u64; 4]>,
    words: Vec<HashMap<u16, Vec<u32>>>,
}

fn word(h: &[u64; 4], c: usize) -> u16 {
    ((h[c / 4] >> (48 - 16 * (c % 4))) & 0xffff) as u16
}

impl PdqIndex {
    pub fn new(hashes: Vec<[u64; 4]>) -> PdqIndex {
        let mut words: Vec<HashMap<u16, Vec<u32>>> = vec![HashMap::new(); 16];
        for (i, h) in hashes.iter().enumerate() {
            for (c, m) in words.iter_mut().enumerate() {
                m.entry(word(h, c)).or_default().push(i as u32);
            }
        }
        PdqIndex { hashes, words }
    }

    pub fn len(&self) -> usize {
        self.hashes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty()
    }

    /// All entries up to distance `radius` (≤ 31) from `h`: (index, distance).
    pub fn query(
        &self,
        h: &[u64; 4],
        radius: u32,
        seen: &mut Vec<u32>,
        stamp: u32,
    ) -> Vec<(usize, u32)> {
        let radius = radius.min(SIMILAR);
        if seen.len() < self.hashes.len() {
            seen.resize(self.hashes.len(), 0);
        }
        let mut out = vec![];
        // Up to distance 15 one of the 16 words is equal (16 × 1 > 15): the 16 one-bit
        // neighbours of each word need not be looked up. Stacks at level `strict` (≤ 10) cost
        // a seventeenth of the lookups then; with hundreds of thousands of images the stacks are
        // computed in seconds instead of minutes.
        let first = if radius < 16 { 16 } else { 0 };
        for (c, m) in self.words.iter().enumerate() {
            let w = word(h, c);
            for flip in first..=16u32 {
                let key = if flip == 16 { w } else { w ^ (1 << flip) };
                if let Some(ids) = m.get(&key) {
                    for &i in ids {
                        let iu = i as usize;
                        if seen[iu] == stamp {
                            continue;
                        }
                        seen[iu] = stamp;
                        let d = pdq::distance_words(h, &self.hashes[iu]);
                        if d <= radius {
                            out.push((iu, d));
                        }
                    }
                }
            }
        }
        out
    }
}

/// Stack levels: `strict` and `normal` require close shape and close colour, `similar` only
/// close shape (suggestion, never stacked).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Strict,
    Normal,
    Similar,
}

impl Level {
    pub fn parse(s: &str) -> Option<Level> {
        match s {
            "strict" => Some(Level::Strict),
            "normal" => Some(Level::Normal),
            "similar" => Some(Level::Similar),
            _ => None,
        }
    }
    fn limits(self) -> (u32, Option<u32>) {
        match self {
            Level::Strict => (STRICT, Some(COLOR_STRICT)),
            Level::Normal => (NORMAL, Some(COLOR_NORMAL)),
            Level::Similar => (SIMILAR, None),
        }
    }
}

/// The similarity index of a case: images, index over the originals, stacks per level.
pub struct Similarity {
    pub images: Vec<Image>,
    by_sha: HashMap<String, usize>,
    index: PdqIndex,
    /// Per level (strict, normal): image → representative of the stack (index).
    groups: [Vec<usize>; 2],
    /// Per level: representative → number of images in the stack.
    sizes: [HashMap<usize, usize>; 2],
}

/// A neighbour of an image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Neighbor {
    pub sha256: String,
    pub distance: u32,
    pub color_distance: Option<u32>,
    /// Same stack at level `strict` or `normal`.
    pub strict: bool,
    pub normal: bool,
}

impl Similarity {
    pub fn build(images: Vec<Image>) -> Similarity {
        let index = PdqIndex::new(images.iter().map(|i| i.variants[0]).collect());
        let by_sha = images
            .iter()
            .enumerate()
            .map(|(i, im)| (im.sha256.clone(), i))
            .collect();
        let mut s = Similarity {
            images,
            by_sha,
            index,
            groups: [vec![], vec![]],
            sizes: [HashMap::new(), HashMap::new()],
        };
        s.groups = [s.cluster(Level::Strict), s.cluster(Level::Normal)];
        for (k, g) in s.groups.iter().enumerate() {
            for r in g {
                *s.sizes[k].entry(*r).or_default() += 1;
            }
        }
        s
    }

    /// Stack of an image at level `strict` or `normal`: key (SHA-256 of the
    /// representative) and number of images; `None` if the image stands alone.
    pub fn stack(&self, sha256: &str, level: Level) -> Option<(&str, usize)> {
        let i = *self.by_sha.get(sha256)?;
        let k = match level {
            Level::Strict => 0,
            Level::Normal => 1,
            Level::Similar => return None,
        };
        let r = self.groups[k][i];
        let n = self.sizes[k].get(&r).copied().unwrap_or(1);
        (n > 1).then(|| (self.images[r].sha256.as_str(), n))
    }

    /// Is there a hash for this image in the index?
    pub fn contains(&self, sha256: &str) -> bool {
        self.by_sha.contains_key(sha256)
    }

    pub fn len(&self) -> usize {
        self.images.len()
    }

    pub fn is_empty(&self) -> bool {
        self.images.is_empty()
    }

    /// Smallest distance from image `i` to image `j` over the eight variants of `i`.
    fn distance(&self, i: usize, j: usize) -> u32 {
        let t = &self.images[j].variants[0];
        self.images[i]
            .variants
            .iter()
            .map(|v| pdq::distance_words(v, t))
            .min()
            .unwrap_or(256)
    }

    /// Neighbours of image `i` up to distance `radius` (over all variants), without `i` itself.
    fn neighbors_of(
        &self,
        i: usize,
        radius: u32,
        seen: &mut Vec<u32>,
        stamp: &mut u32,
    ) -> Vec<(usize, u32)> {
        let mut best: HashMap<usize, u32> = HashMap::new();
        for v in &self.images[i].variants {
            *stamp = stamp.wrapping_add(1).max(1);
            for (j, d) in self.index.query(v, radius, seen, *stamp) {
                if j != i {
                    let e = best.entry(j).or_insert(d);
                    *e = (*e).min(d);
                }
            }
        }
        let mut v: Vec<(usize, u32)> = best.into_iter().collect();
        v.sort();
        v
    }

    fn close(&self, i: usize, j: usize, d: u32, level: Level) -> bool {
        let (max, color) = level.limits();
        d <= max
            && match color {
                Some(c) => pdq::color_distance(&self.images[i].color, &self.images[j].color)
                    .is_some_and(|x| x <= c),
                None => true,
            }
    }

    /// Stacks by the representative method (no chaining): images by quality
    /// descending, then SHA-256; each still free image becomes a representative and takes in all free
    /// images near it. Images below the minimum quality stay alone.
    fn cluster(&self, level: Level) -> Vec<usize> {
        let n = self.images.len();
        let mut group: Vec<usize> = (0..n).collect();
        let mut taken = vec![false; n];
        let mut order: Vec<usize> = (0..n).collect();
        order.sort_by(|a, b| {
            self.images[*b]
                .quality
                .cmp(&self.images[*a].quality)
                .then_with(|| self.images[*a].sha256.cmp(&self.images[*b].sha256))
        });
        let mut seen = vec![0u32; n];
        let mut stamp = 0u32;
        let (radius, _) = level.limits();
        for &i in &order {
            if taken[i] {
                continue;
            }
            taken[i] = true;
            if self.images[i].quality < MIN_QUALITY {
                continue;
            }
            for (j, d) in self.neighbors_of(i, radius, &mut seen, &mut stamp) {
                if !taken[j] && self.images[j].quality >= MIN_QUALITY && self.close(i, j, d, level)
                {
                    taken[j] = true;
                    group[j] = i;
                }
            }
        }
        group
    }

    /// Stack key (SHA-256 of the representative) of an image at level `strict` or `normal`.
    pub fn group_of(&self, sha256: &str, level: Level) -> Option<&str> {
        let i = *self.by_sha.get(sha256)?;
        let g = match level {
            Level::Strict => &self.groups[0],
            Level::Normal => &self.groups[1],
            Level::Similar => return None,
        };
        Some(self.images[g[i]].sha256.as_str())
    }

    /// Does the image have a stack with more than one image?
    pub fn members(&self, sha256: &str, level: Level) -> Vec<&str> {
        let Some(key) = self.group_of(sha256, level) else {
            return vec![];
        };
        let Some(&k) = self.by_sha.get(key) else {
            return vec![];
        };
        let g = match level {
            Level::Strict => &self.groups[0],
            _ => &self.groups[1],
        };
        g.iter()
            .enumerate()
            .filter(|(_, r)| **r == k)
            .map(|(i, _)| self.images[i].sha256.as_str())
            .collect()
    }

    /// Is the image too uniform for PDQ (quality below [`MIN_QUALITY`])? Its hash says nothing
    /// about its content; stacks, similar images and PDQ lists leave it out.
    pub fn too_uniform(&self, sha256: &str) -> bool {
        self.by_sha
            .get(sha256)
            .is_some_and(|&i| self.images[i].quality < MIN_QUALITY)
    }

    /// Number of images too uniform for PDQ ([`Similarity::too_uniform`]).
    pub fn uniform_count(&self) -> usize {
        self.images
            .iter()
            .filter(|i| i.quality < MIN_QUALITY)
            .count()
    }

    /// Similar images (distance ≤ 31) with stack membership; at most `limit`, by distance. Like
    /// stacks and PDQ lists only images of sufficient quality: flat images all have nearly the same
    /// hash and would come up as "similar" to each other whatever they show.
    pub fn neighbors(&self, sha256: &str, limit: usize) -> Vec<Neighbor> {
        let Some(&i) = self.by_sha.get(sha256) else {
            return vec![];
        };
        if self.images[i].quality < MIN_QUALITY {
            return vec![];
        }
        let mut seen = vec![0u32; self.images.len()];
        let mut stamp = 0u32;
        let mut v: Vec<Neighbor> = self
            .neighbors_of(i, SIMILAR, &mut seen, &mut stamp)
            .into_iter()
            .filter(|(j, _)| self.images[*j].quality >= MIN_QUALITY)
            .map(|(j, _)| {
                let d = self.distance(i, j).min(self.distance(j, i));
                Neighbor {
                    sha256: self.images[j].sha256.clone(),
                    distance: d,
                    color_distance: pdq::color_distance(
                        &self.images[i].color,
                        &self.images[j].color,
                    ),
                    strict: self.groups[0][i] == self.groups[0][j],
                    normal: self.groups[1][i] == self.groups[1][j],
                }
            })
            .collect();
        v.sort_by(|a, b| (a.distance, &a.sha256).cmp(&(b.distance, &b.sha256)));
        v.truncate(limit);
        v
    }

    /// Matching of a PDQ list: images (quality ≥ 50) of which one variant is at most 31 bits from
    /// a list entry.
    pub fn match_entries(&self, entries: &[Entry]) -> Vec<FileHit> {
        let list: Vec<(&Entry, [u64; 4])> = entries
            .iter()
            .filter(|e| e.algo == "pdq")
            .filter_map(|e| pdq::words(&e.value).map(|w| (e, w)))
            .collect();
        let index = PdqIndex::new(list.iter().map(|(_, w)| *w).collect());
        let mut seen = vec![0u32; index.len()];
        let mut stamp = 0u32;
        let mut out = vec![];
        for im in self.images.iter().filter(|i| i.quality >= MIN_QUALITY) {
            let mut best: HashMap<usize, u32> = HashMap::new();
            for v in &im.variants {
                stamp = stamp.wrapping_add(1).max(1);
                for (j, d) in index.query(v, crate::lists::PDQ_MATCH_DISTANCE, &mut seen, stamp) {
                    let e = best.entry(j).or_insert(d);
                    *e = (*e).min(d);
                }
            }
            // In list order, so the same entry always remains for the same value.
            let mut best: Vec<(usize, u32)> = best.into_iter().collect();
            best.sort_unstable();
            for (j, d) in best {
                let e = list[j].0;
                out.push(FileHit {
                    sha256: im.sha256.clone(),
                    algo: "pdq".into(),
                    value: e.value.clone(),
                    category: e.category.clone(),
                    label: e.label.clone(),
                    distance: Some(d),
                });
            }
        }
        // Stable sort; the same value several times in the list gives one hit (as with
        // hash lists), with category and label of the first entry.
        out.sort_by(|a, b| (&a.sha256, &a.value).cmp(&(&b.sha256, &b.value)));
        out.dedup_by(|a, b| a.sha256 == b.sha256 && a.value == b.value);
        out
    }
}

/// Matching of PDQ entries against the hashes in the case file (and in the attached sidecar).
pub fn match_pdq_entries(c: &Connection, entries: &[Entry]) -> Result<Vec<FileHit>> {
    let images = load(c)?;
    if images.is_empty() {
        return Err(crate::CaseError::Other(
            "Similarity index of the case missing (no PDQ hashes)".into(),
        ));
    }
    Ok(Similarity::build(images).match_entries(entries))
}

impl crate::notes::Notes {
    /// Stores hashes computed later in the sidecar (older case files without `perceptual`).
    pub fn put_perceptual(&self, rows: &[(String, Option<crate::pdq::Perceptual>)]) -> Result<()> {
        let tx = self.conn().unchecked_transaction()?;
        {
            let mut ok = tx.prepare(
                "INSERT OR REPLACE INTO perceptual(sha256, pdq, dihedral, quality, color) VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;
            let mut failed = tx.prepare(
                "INSERT OR REPLACE INTO perceptual_failed(sha256, reason) VALUES (?1, ?2)",
            )?;
            for (sha, p) in rows {
                match p {
                    Some(p) => {
                        ok.execute(rusqlite::params![
                            sha,
                            p.pdq,
                            p.dihedral.join(","),
                            i64::from(p.quality),
                            p.color
                        ])?;
                    }
                    None => {
                        failed.execute(rusqlite::params![sha, "not readable or not an image"])?;
                    }
                }
            }
        }
        tx.execute(
            "INSERT OR REPLACE INTO meta(key, value) VALUES ('perceptual_version', ?1)",
            [crate::pdq::VERSION],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn img(sha: &str, h: [u64; 4], color: u8) -> Image {
        Image {
            sha256: sha.into(),
            variants: [
                h, [!0; 4], [!0; 4], [!0; 4], [!0; 4], [!0; 4], [!0; 4], [!0; 4],
            ],
            quality: 100,
            color: vec![color; 48],
        }
    }

    #[test]
    fn index_finds_everything_up_to_31_bits() {
        let base = [
            0x0123_4567_89ab_cdef,
            0xfedc_ba98_7654_3210,
            0x0f0f_0f0f_0f0f_0f0f,
            0,
        ];
        let mut hashes = vec![];
        for d in 0..40u32 {
            let mut h = base;
            for b in 0..d {
                // Deviations spread over all words.
                let bit = (b * 37) % 256;
                h[(bit / 64) as usize] ^= 1 << (bit % 64);
            }
            hashes.push(h);
        }
        let idx = PdqIndex::new(hashes.clone());
        let mut seen = vec![];
        let found = idx.query(&base, 31, &mut seen, 1);
        let mut ids: Vec<usize> = found.iter().map(|(i, _)| *i).collect();
        ids.sort();
        assert_eq!(ids, (0..32).collect::<Vec<_>>());
        for (i, d) in found {
            assert_eq!(d, i as u32);
        }
        // Small radii look up only equal words; still complete.
        for r in [0u32, 10, 15, 16, 20] {
            let mut ids: Vec<usize> = idx
                .query(&base, r, &mut seen, 2 + r)
                .iter()
                .map(|(i, _)| *i)
                .collect();
            ids.sort();
            assert_eq!(ids, (0..=r as usize).collect::<Vec<_>>(), "radius {r}");
        }
    }

    #[test]
    fn stacks_need_shape_and_colour() {
        let a = [1u64, 2, 3, 4];
        let mut b = a;
        b[0] ^= 0b111; // 3 Bit
        let mut c = a;
        c[1] ^= 0xff_ffff; // 24 Bit
        let s = Similarity::build(vec![
            img("a", a, 10),
            img("b", b, 12),
            img("c", c, 10),
            img("d", b, 200),
        ]);
        assert_eq!(
            s.group_of("a", Level::Strict),
            s.group_of("b", Level::Strict)
        );
        // Same shape, different colour: not nearly the same.
        assert_ne!(
            s.group_of("a", Level::Strict),
            s.group_of("d", Level::Strict)
        );
        // 24 bits: only "similar".
        assert_ne!(
            s.group_of("a", Level::Normal),
            s.group_of("c", Level::Normal)
        );
        let n = s.neighbors("a", 10);
        let names: Vec<&str> = n.iter().map(|x| x.sha256.as_str()).collect();
        assert_eq!(names, ["b", "d", "c"]);
        assert!(n[0].strict && !n[1].strict && !n[2].normal);
        let hits = s.match_entries(&[Entry {
            algo: "pdq".into(),
            value: a.iter().map(|w| format!("{w:016x}")).collect(),
            category: None,
            label: Some("Vorlage".into()),
        }]);
        let shas: Vec<&str> = hits.iter().map(|h| h.sha256.as_str()).collect();
        assert_eq!(shas, ["a", "b", "c", "d"]);
    }

    /// Images too uniform for PDQ have no similar images and are no one's similar image, as in
    /// stacks and PDQ lists; the index counts them.
    #[test]
    fn uniform_images_are_not_compared() {
        let a = [1u64, 2, 3, 4];
        let mut b = a;
        b[0] ^= 0b11;
        let mut flat = img("flat", a, 10);
        flat.quality = MIN_QUALITY - 1;
        let s = Similarity::build(vec![img("a", a, 10), img("b", b, 10), flat]);
        assert!(s.too_uniform("flat") && !s.too_uniform("a") && !s.too_uniform("x"));
        assert_eq!(s.uniform_count(), 1);
        assert!(s.neighbors("flat", 10).is_empty());
        let names: Vec<String> = s.neighbors("a", 10).into_iter().map(|n| n.sha256).collect();
        assert_eq!(names, ["b"]);
    }

    /// The same value several times in the list: one hit per image, always with the first entry.
    #[test]
    fn duplicate_list_values_give_one_deterministic_hit() {
        let a = [1u64, 2, 3, 4];
        let s = Similarity::build(vec![img("a", a, 10)]);
        let value: String = a.iter().map(|w| format!("{w:016x}")).collect();
        let entries: Vec<Entry> = (0..40)
            .map(|i| Entry {
                algo: "pdq".into(),
                value: value.clone(),
                category: None,
                label: Some(format!("Entry {i:02}")),
            })
            .collect();
        for _ in 0..20 {
            let hits = s.match_entries(&entries);
            assert_eq!(hits.len(), 1);
            assert_eq!(hits[0].label.as_deref(), Some("Entry 00"));
        }
    }
}
