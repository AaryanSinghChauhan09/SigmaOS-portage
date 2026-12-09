//! Portage package-db model (Gentoo-style /var/db/pkg + .ebuild atoms).
//!
//! Parses installed-package metadata (DESCRIPTION, IUSE, USE, SLOT,
//! KEYWORDS, LICENSE, HOMEPAGE, DEPEND, RDEPEND, CONTENTS), .ebuild
//! filenames (name-version-rN), categories, and emerge dependency
//! atoms (name[version][use-flags][slot]).

use std::collections::BTreeMap;
use std::path::Path;

// ---------------- ebuild filename ----------------

/// A parsed `.ebuild` package-version.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PackageId {
    pub name: String,
    /// Upstream version (may contain letters/dots/underscores).
    pub version: String,
    /// Revision number (0 if none).
    pub revision: u32,
}

impl PackageId {
    /// Parse `app-containers/squid-6.6-r1.ebuild` or `squid-6.6-r1`.
    pub fn parse(spec: &str) -> Option<Self> {
        let spec = spec.trim().trim_end_matches(".ebuild");
        // strip category prefix
        let base = spec.rsplit('/').next().unwrap_or(spec);
        // find last '-' before optional -rN
        let (stem, rev) = match base.rfind("-r") {
            Some(i) if base[i + 2..].chars().all(|c| c.is_ascii_digit()) => {
                let r: u32 = base[i + 2..].parse().ok()?;
                (&base[..i], r)
            }
            _ => (base, 0),
        };
        // split name-version at LAST '-' followed by digit
        let mut split = None;
        for (i, _) in stem.match_indices('-') {
            let after = &stem[i + 1..];
            if after
                .chars()
                .next()
                .map(|c| c.is_ascii_digit())
                .unwrap_or(false)
            {
                split = Some(i);
            }
        }
        let i = split?;
        Some(Self {
            name: stem[..i].to_string(),
            version: stem[i + 1..].to_string(),
            revision: rev,
        })
    }

    /// Canonical `name-version` (no revision).
    pub fn pv(&self) -> String {
        format!("{}-{}", self.name, self.version)
    }

    /// Full spec `name-version-rN` (r0 omitted like portage).
    pub fn full(&self) -> String {
        if self.revision == 0 {
            self.pv()
        } else {
            format!("{}-r{}", self.pv(), self.revision)
        }
    }
}

/// Split `category/package` into parts.
pub fn split_category(spec: &str) -> Option<(&str, &str)> {
    spec.split_once('/')
}

// ---------------- emerge atoms ----------------

/// A dependency atom like `dev-libs/openssl[ssl]` or `>=dev-lang/python-3.11`.
#[derive(Debug, Clone, PartialEq)]
pub struct Atom {
    /// Operator prefix ("", ">=", "<=", "=", "~", ">", "<").
    pub op: String,
    /// Package name (with optional category).
    pub name: String,
    /// Optional exact version constraint (e.g. "3.11").
    pub version: Option<String>,
    /// Use-flag requirements `[...]` (split on +/-? portage uses single list).
    pub use_flags: Vec<String>,
    /// Slot requirement `:slot` or `:=slot`.
    pub slot: Option<String>,
    /// `||` alternative group marker — atoms grouped by caller.
    pub raw: String,
}

/// Parse an emerge atom.
pub fn parse_atom(s: &str) -> Option<Atom> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    let mut rest = s;
    let mut op = String::new();
    for prefix in [">=", "<=", "=", "~>", "~", ">", "<"] {
        if let Some(r) = rest.strip_prefix(prefix) {
            op = prefix.to_string();
            rest = r;
            break;
        }
    }
    // slot: name:slot or name:=slot — split on LAST ':' before any '['
    let mut slot = None;
    let mut name_part = rest;
    if let Some(ci) = rest.find(':') {
        let after = &rest[ci + 1..];
        if !after.contains('[') {
            slot = Some(after.trim_end_matches(')').to_string());
            name_part = &rest[..ci];
        }
    }
    // use flags [...]
    let mut use_flags = Vec::new();
    let mut name_ver = name_part;
    if let Some(ob) = name_part.find('[') {
        if let Some(cb) = name_part[ob..].find(']') {
            let inner = &name_part[ob + 1..ob + cb];
            use_flags = inner.split_whitespace().map(String::from).collect();
            name_ver = &name_part[..ob];
        }
    }
    // name-version split at last '-' + digit
    let (name, version) = match name_ver.rfind('-') {
        Some(i)
            if name_ver[i + 1..]
                .chars()
                .next()
                .map(|c| c.is_ascii_digit())
                .unwrap_or(false) =>
        {
            (
                name_ver[..i].to_string(),
                Some(name_ver[i + 1..].to_string()),
            )
        }
        _ => (name_ver.to_string(), None),
    };
    if name.is_empty() {
        return None;
    }
    Some(Atom {
        op,
        name,
        version,
        use_flags,
        slot,
        raw: s.to_string(),
    })
}

/// Split a dependency string on `||` into alternative groups.
pub fn dep_alternatives(dep: &str) -> Vec<Vec<Atom>> {
    dep.split("||")
        .map(|group| group.split_whitespace().filter_map(parse_atom).collect())
        .filter(|g: &Vec<Atom>| !g.is_empty())
        .collect()
}

// ---------------- installed package db ----------------

/// Metadata for one installed package (/var/db/pkg/<cat>/<pkg>-<ver>/).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InstalledPkg {
    /// e.g. "app-containers/squid-6.6-r1"
    pub id: String,
    pub description: String,
    /// USE flags currently enabled.
    pub use_flags: Vec<String>,
    /// IUSE flags the ebuild offers.
    pub iuse: Vec<String>,
    /// SLOT value.
    pub slot: String,
    /// KEYWORDS (arch list).
    pub keywords: Vec<String>,
    /// LICENSE list.
    pub licenses: Vec<String>,
    pub homepage: String,
    /// Build-time deps (DEPEND).
    pub depend: Vec<String>,
    /// Run-time deps (RDEPEND/PDEPEND).
    pub rdepend: Vec<String>,
    /// Files installed (from CONTENTS).
    pub contents: Vec<String>,
}

impl InstalledPkg {
    /// Load package db dir into a map keyed by `cat/pkg-ver`.
    pub fn load_db(root: &Path) -> std::io::Result<BTreeMap<String, InstalledPkg>> {
        let mut out = BTreeMap::new();
        for cat_ent in std::fs::read_dir(root)? {
            let cat_ent = cat_ent?;
            if !cat_ent.file_type()?.is_dir() {
                continue;
            }
            let cat = cat_ent.file_name().to_string_lossy().to_string();
            for pkg_ent in std::fs::read_dir(cat_ent.path())? {
                let pkg_ent = pkg_ent?;
                if !pkg_ent.file_type()?.is_dir() {
                    continue;
                }
                let pv = pkg_ent.file_name().to_string_lossy().to_string();
                let id = format!("{cat}/{pv}");
                let dir = pkg_ent.path();
                let mut p = InstalledPkg {
                    id: id.clone(),
                    ..Default::default()
                };
                if let Ok(t) = std::fs::read_to_string(dir.join("DESCRIPTION")) {
                    p.description = t.lines().next().unwrap_or("").trim().to_string();
                }
                if let Ok(t) = std::fs::read_to_string(dir.join("USE")) {
                    p.use_flags = t.split_whitespace().map(String::from).collect();
                }
                if let Ok(t) = std::fs::read_to_string(dir.join("IUSE")) {
                    p.iuse = t.split_whitespace().map(String::from).collect();
                }
                if let Ok(t) = std::fs::read_to_string(dir.join("SLOT")) {
                    p.slot = t.trim().to_string();
                }
                if let Ok(t) = std::fs::read_to_string(dir.join("KEYWORDS")) {
                    p.keywords = t.split_whitespace().map(String::from).collect();
                }
                if let Ok(t) = std::fs::read_to_string(dir.join("LICENSE")) {
                    p.licenses = t.split_whitespace().map(String::from).collect();
                }
                if let Ok(t) = std::fs::read_to_string(dir.join("HOMEPAGE")) {
                    p.homepage = t.trim().to_string();
                }
                if let Ok(t) = std::fs::read_to_string(dir.join("DEPEND")) {
                    p.depend = t.split_whitespace().map(String::from).collect();
                }
                if let Ok(t) = std::fs::read_to_string(dir.join("RDEPEND")) {
                    p.rdepend = t.split_whitespace().map(String::from).collect();
                } else if let Ok(t) = std::fs::read_to_string(dir.join("PDEPEND")) {
                    p.rdepend = t.split_whitespace().map(String::from).collect();
                }
                if let Ok(t) = std::fs::read_to_string(dir.join("CONTENTS")) {
                    p.contents = t
                        .lines()
                        .filter_map(|l| l.split_whitespace().nth(1).map(String::from))
                        .collect();
                }
                out.insert(id, p);
            }
        }
        Ok(out)
    }

    /// Whether package is installed for current arch (KEYWORDS has arch
    /// or ~arch).
    pub fn keyword_ok(&self, arch: &str) -> bool {
        self.keywords
            .iter()
            .any(|k| k == arch || *k == format!("~{arch}"))
    }
}

/// `equery depends`-style: does installed pkg satisfy an atom?
pub fn satisfies(pkg: &InstalledPkg, atom: &Atom) -> bool {
    let pkg_id = PackageId::parse(&pkg.id).unwrap_or(PackageId {
        name: pkg.id.clone(),
        version: String::new(),
        revision: 0,
    });
    // name match (atom may include category)
    let atom_name = atom.name.rsplit('/').next().unwrap_or(&atom.name);
    if pkg_id.name != atom_name {
        return false;
    }
    // version constraint (simple prefix/exact compare)
    if let Some(av) = &atom.version {
        if !version_satisfies(&pkg_id.version, av, &atom.op) {
            return false;
        }
    }
    // slot check
    if let Some(aslot) = &atom.slot {
        if pkg.slot != *aslot {
            return false;
        }
    }
    true
}

/// Simple version comparison honoring portage op prefixes.
fn version_satisfies(have: &str, want: &str, op: &str) -> bool {
    let cmp = ver_cmp(have, want);
    match op {
        "" | "=" => cmp == 0,
        ">=" => cmp >= 0,
        "<=" => cmp <= 0,
        ">" => cmp > 0,
        "<" => cmp < 0,
        "~" => cmp >= 0, // ~ is prefix-ish; approximate
        _ => cmp == 0,
    }
}

/// Compare dotted versions (numeric segments compared numerically).
fn ver_cmp(a: &str, b: &str) -> i32 {
    let mut ai = a.split(['.', '_', '-']).peekable();
    let mut bi = b.split(['.', '_', '-']).peekable();
    loop {
        match (ai.next(), bi.next()) {
            (None, None) => return 0,
            (None, Some(_)) => return -1,
            (Some(_), None) => return 1,
            (Some(x), Some(y)) => {
                let xn: u64 = x.parse().unwrap_or(0);
                let yn: u64 = y.parse().unwrap_or(0);
                if xn != yn {
                    return if xn < yn { -1 } else { 1 };
                }
                if x != y && xn == yn {
                    // same numeric, different string (e.g. alpha vs beta)
                    return x.cmp(y) as i32;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ebuild_names() {
        let p = PackageId::parse("app-containers/squid-6.6-r1.ebuild").unwrap();
        assert_eq!(p.name, "squid");
        assert_eq!(p.version, "6.6");
        assert_eq!(p.revision, 1);
        assert_eq!(p.full(), "squid-6.6-r1");
        let p2 = PackageId::parse("dev-lang/python-3.11.4").unwrap();
        assert_eq!(p2.revision, 0);
        assert_eq!(p2.full(), "python-3.11.4");
        assert!(PackageId::parse("no-version-here").is_none());
    }

    #[test]
    fn parses_atoms() {
        let a = parse_atom(">=dev-lang/python-3.11[ssl]").unwrap();
        assert_eq!(a.op, ">=");
        assert_eq!(a.name, "dev-lang/python");
        assert_eq!(a.version.as_deref(), Some("3.11"));
        assert_eq!(a.use_flags, vec!["ssl".to_string()]);

        let b = parse_atom("dev-libs/openssl:0/ssl").unwrap();
        assert_eq!(b.slot.as_deref(), Some("0/ssl"));

        let c = parse_atom("virtual/libc").unwrap();
        assert_eq!(c.name, "virtual/libc");
        assert!(c.version.is_none());
    }

    #[test]
    fn dep_alternatives_groups() {
        let groups = dep_alternatives("dev-libs/openssl || net-libs/gnutls dev-util/pkgconf");
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].len(), 1);
        // "A || B C" → group1=[A], group2=[B,C]
        assert_eq!(groups[0][0].name, "dev-libs/openssl");
        assert_eq!(groups[1][0].name, "net-libs/gnutls");
        assert_eq!(groups[1][1].name, "dev-util/pkgconf");
    }

    #[test]
    fn version_compare() {
        assert_eq!(ver_cmp("3.11.4", "3.11"), 1);
        assert_eq!(ver_cmp("6.6", "6.6"), 0);
        assert_eq!(ver_cmp("1.10", "1.9"), 1);
        assert!(version_satisfies("3.11.4", "3.11", ">="));
        assert!(!version_satisfies("3.9", "3.11", ">="));
    }

    #[test]
    fn satisfies_atom() {
        let pkg = InstalledPkg {
            id: "dev-lang/python-3.11.4".into(),
            slot: "3.11".into(),
            ..Default::default()
        };
        let a = parse_atom(">=dev-lang/python-3.11").unwrap();
        assert!(satisfies(&pkg, &a));
        let b = parse_atom("dev-lang/python:3.11").unwrap();
        assert!(satisfies(&pkg, &b));
        let c = parse_atom("dev-lang/ruby-3.0").unwrap();
        assert!(!satisfies(&pkg, &c));
    }

    #[test]
    fn loads_db_fixture() {
        let tmp = std::env::temp_dir().join(format!("portage-{}", std::process::id()));
        let d = tmp.join("dev-lang/python-3.11.4");
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("DESCRIPTION"), "Python language\n").unwrap();
        std::fs::write(d.join("USE"), "ssl readline\n").unwrap();
        std::fs::write(d.join("IUSE"), "ssl readline tk\n").unwrap();
        std::fs::write(d.join("SLOT"), "3.11\n").unwrap();
        std::fs::write(d.join("KEYWORDS"), "amd64 ~amd64\n").unwrap();
        std::fs::write(d.join("LICENSE"), "PSF-2.1\n").unwrap();
        std::fs::write(d.join("RDEPEND"), "dev-libs/openssl virtual/libc\n").unwrap();
        std::fs::write(d.join("CONTENTS"), "obj /usr/bin/python3 f\n").unwrap();

        let db = InstalledPkg::load_db(&tmp).unwrap();
        let p = db.get("dev-lang/python-3.11.4").unwrap();
        assert_eq!(p.description, "Python language");
        assert_eq!(p.use_flags, vec!["ssl".to_string(), "readline".to_string()]);
        assert_eq!(p.slot, "3.11");
        assert!(p.keyword_ok("amd64"));
        assert_eq!(p.rdepend.len(), 2);
        assert!(p.contents.contains(&"/usr/bin/python3".to_string()));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
