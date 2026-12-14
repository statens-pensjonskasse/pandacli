use indicatif::{ProgressBar, ProgressStyle};
use rayon::prelude::*;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::hash::{DefaultHasher, Hasher};
use std::io::{self, BufRead, Write};
use std::path::Path;

use super::io_utils::aapne_fil_som_leser;

pub struct Innstillinger {
    /// 0-indekserte kolonner som ikke tas med i sammenligningen. Sortert og unik.
    pub ignorer_kolonner: Vec<usize>,
    pub streng_rekkefolge: bool,
    pub maks_eksempler: usize,
}

impl Innstillinger {
    pub fn new(mut ignorer_kolonner: Vec<usize>, streng_rekkefolge: bool, maks: usize) -> Self {
        ignorer_kolonner.sort_unstable();
        ignorer_kolonner.dedup();
        Innstillinger {
            ignorer_kolonner,
            streng_rekkefolge,
            maks_eksempler: maks,
        }
    }
}

#[derive(Debug)]
pub struct Filpar {
    pub navn: String,
    pub venstre: Option<String>,
    pub hoyre: Option<String>,
}

#[derive(Debug, PartialEq)]
pub struct Linje {
    pub nr: u64,
    pub innhold: Vec<u8>,
}

/// Ulik linje ved `--streng-rekkefolge`. `None` betyr at fila er slutt.
#[derive(Debug, PartialEq)]
pub struct LinjeAvvik {
    pub nr: u64,
    pub venstre: Option<Vec<u8>>,
    pub hoyre: Option<Vec<u8>>,
}

#[derive(Debug, PartialEq)]
pub enum Detaljer {
    /// Rader som finnes flere ganger i den ene fila enn i den andre.
    Uordnet {
        bare_venstre: u64,
        bare_hoyre: u64,
        eksempler_venstre: Vec<Linje>,
        eksempler_hoyre: Vec<Linje>,
    },
    /// Linjenummer der filene er ulike, med innholdet på hver side.
    Ordnet {
        ulike_linjer: u64,
        eksempler: Vec<LinjeAvvik>,
    },
}

#[derive(Debug, PartialEq)]
pub struct Forskjell {
    pub rader_venstre: u64,
    pub rader_hoyre: u64,
    pub detaljer: Detaljer,
}

#[derive(Debug, PartialEq)]
pub enum Status {
    Like,
    Ulike(Forskjell),
    BareVenstre,
    BareHoyre,
    Feil(String),
}

pub struct Resultat {
    pub navn: String,
    pub status: Status,
}

/// Kjører hele kommandoen og skriver rapporten til stdout. Gir `true` hvis alt er likt.
pub fn kjor_diff(venstre: &str, hoyre: &str, inn: &Innstillinger) -> bool {
    let (par, feil) = match finn_filpar(venstre, hoyre) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("❌ {}", e);
            return false;
        }
    };
    if par.is_empty() && feil.is_empty() {
        eprintln!(
            "❌ Fant ingen CSV-filer (.csv eller .gz) i '{}' eller '{}'.",
            venstre, hoyre
        );
        return false;
    }

    let resultater = sammenlign_alle(&par, inn);

    let stdout = io::stdout();
    let mut ut = io::BufWriter::new(stdout.lock());
    // Ignorerer skrivefeil som "broken pipe", f.eks. ved `pcli diff a b | head`.
    let _ = skriv_rapport(&mut ut, &resultater, &feil, venstre, hoyre, inn);

    feil.is_empty() && resultater.iter().all(|r| r.status == Status::Like)
}

/// Finner filpar å sammenligne. To filer gir ett par. To mapper gir ett par per
/// filnavn, der UUID-er i navnet og `.gz` ignoreres, slik at `a-<uuid>.csv.gz`
/// i den ene mappa pares med `a-<annen uuid>.csv.gz` i den andre.
/// Returnerer parene og feil for navn som matcher flere filer i samme mappe.
pub fn finn_filpar(venstre: &str, hoyre: &str) -> Result<(Vec<Filpar>, Vec<String>), String> {
    let (v, h) = (Path::new(venstre), Path::new(hoyre));
    for sti in [v, h] {
        if !sti.exists() {
            return Err(format!("'{}' finnes ikke.", sti.display()));
        }
    }

    if v.is_file() && h.is_file() {
        let navn = v
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| venstre.to_string());
        return Ok((
            vec![Filpar {
                navn,
                venstre: Some(venstre.to_string()),
                hoyre: Some(hoyre.to_string()),
            }],
            Vec::new(),
        ));
    }
    if !(v.is_dir() && h.is_dir()) {
        return Err(format!(
            "'{}' og '{}' må enten begge være filer eller begge være mapper.",
            venstre, hoyre
        ));
    }

    let mut feil = Vec::new();
    let filer_v = grupper_på_nøkkel(venstre, &mut feil)?;
    let filer_h = grupper_på_nøkkel(hoyre, &mut feil)?;

    let mut alle: BTreeMap<String, (Option<NavnOgSti>, Option<NavnOgSti>)> = BTreeMap::new();
    for (nøkkel, fil) in filer_v {
        alle.entry(nøkkel).or_default().0 = Some(fil);
    }
    for (nøkkel, fil) in filer_h {
        alle.entry(nøkkel).or_default().1 = Some(fil);
    }

    let mut par: Vec<Filpar> = alle
        .into_values()
        .map(|(v, h)| {
            let navn = v.as_ref().or(h.as_ref()).map(|(n, _)| n.clone()).unwrap();
            Filpar {
                navn,
                venstre: v.map(|(_, s)| s),
                hoyre: h.map(|(_, s)| s),
            }
        })
        .collect();
    par.sort_by(|a, b| naturlig_rekkefolge(&a.navn, &b.navn));
    Ok((par, feil))
}

/// Filnavn og full sti.
type NavnOgSti = (String, String);

/// Lister CSV-filene i en mappe som nøkkel -> (filnavn, sti).
/// Nøkler som matcher flere filer legges i `feil` og utelates.
fn grupper_på_nøkkel(
    mappe: &str,
    feil: &mut Vec<String>,
) -> Result<HashMap<String, NavnOgSti>, String> {
    let innhold =
        std::fs::read_dir(mappe).map_err(|e| format!("Klarte ikke lese '{}': {}", mappe, e))?;

    let mut grupper: HashMap<String, Vec<NavnOgSti>> = HashMap::new();
    for oppføring in innhold {
        let oppføring = oppføring.map_err(|e| format!("Klarte ikke lese '{}': {}", mappe, e))?;
        let navn = oppføring.file_name().to_string_lossy().to_string();
        let er_csv = navn.ends_with(".csv") || navn.ends_with(".gz");
        if navn.starts_with('.') || !er_csv || !oppføring.path().is_file() {
            continue;
        }
        let sti = oppføring.path().to_string_lossy().to_string();
        grupper
            .entry(normaliser_filnavn(&navn))
            .or_default()
            .push((navn, sti));
    }

    let mut resultat = HashMap::new();
    for (nøkkel, mut filer) in grupper {
        if filer.len() == 1 {
            resultat.insert(nøkkel, filer.pop().unwrap());
        } else {
            let mut navn: Vec<_> = filer.into_iter().map(|(n, _)| n).collect();
            navn.sort();
            feil.push(format!(
                "Flere filer i '{}' kan ikke skilles fra hverandre når UUID og .gz i navnet ignoreres, og blir ikke sammenlignet: {}",
                mappe,
                navn.join(", ")
            ));
        }
    }
    Ok(resultat)
}

/// Fjerner `.gz` og erstatter UUID-er med `*`.
fn normaliser_filnavn(navn: &str) -> String {
    let navn = navn.strip_suffix(".gz").unwrap_or(navn);
    let b = navn.as_bytes();
    let mut ut = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b.len() - i >= 36 && er_uuid(&b[i..i + 36]) {
            ut.push(b'*');
            i += 36;
        } else {
            ut.push(b[i]);
            i += 1;
        }
    }
    // Kun ASCII er fjernet, så resultatet er fortsatt gyldig UTF-8.
    String::from_utf8(ut).unwrap()
}

fn er_uuid(b: &[u8]) -> bool {
    b.iter().enumerate().all(|(i, c)| match i {
        8 | 13 | 18 | 23 => *c == b'-',
        _ => c.is_ascii_hexdigit(),
    })
}

/// Sorterer tallsekvenser som tall, så `fil2` kommer før `fil10`.
fn naturlig_rekkefolge(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.as_bytes(), b.as_bytes());
    loop {
        match (x.first(), y.first()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(c), Some(d)) if c.is_ascii_digit() && d.is_ascii_digit() => {
                let lx = x.iter().take_while(|c| c.is_ascii_digit()).count();
                let ly = y.iter().take_while(|c| c.is_ascii_digit()).count();
                let tx = trim_nuller(&x[..lx]);
                let ty = trim_nuller(&y[..ly]);
                let o = tx.len().cmp(&ty.len()).then_with(|| tx.cmp(ty));
                if o != Ordering::Equal {
                    return o;
                }
                x = &x[lx..];
                y = &y[ly..];
            }
            (Some(c), Some(d)) => {
                if c != d {
                    return c.cmp(d);
                }
                x = &x[1..];
                y = &y[1..];
            }
        }
    }
}

fn trim_nuller(s: &[u8]) -> &[u8] {
    let n = s.iter().take_while(|c| **c == b'0').count();
    &s[n..]
}

pub fn sammenlign_alle(par: &[Filpar], inn: &Innstillinger) -> Vec<Resultat> {
    let pb = ProgressBar::new(par.len() as u64);
    pb.set_style(
        ProgressStyle::with_template(
            "{spinner:.blue} [{elapsed_precise}] {bar:30.green/black} {pos}/{len} ({percent}%)",
        )
        .unwrap()
        .progress_chars("█▇▆▅▄▃▂▁  "),
    );

    let resultater = par
        .par_iter()
        .map(|p| {
            let status = match (&p.venstre, &p.hoyre) {
                (Some(v), Some(h)) => {
                    let res = if inn.streng_rekkefolge {
                        sammenlign_ordnet(v, h, inn)
                    } else {
                        sammenlign_uordnet(v, h, inn)
                    };
                    res.unwrap_or_else(Status::Feil)
                }
                (Some(_), None) => Status::BareVenstre,
                (None, _) => Status::BareHoyre,
            };
            pb.inc(1);
            Resultat {
                navn: p.navn.clone(),
                status,
            }
        })
        .collect();
    pb.finish_and_clear();
    resultater
}

/// Leser linje for linje uten linjeskift (`\n` eller `\r\n`), og teller linjene.
struct Linjeleser {
    leser: Box<dyn BufRead>,
    buf: Vec<u8>,
    filsti: String,
    nr: u64,
}

impl Linjeleser {
    fn aapne(filsti: &str) -> Result<Self, String> {
        Ok(Linjeleser {
            leser: aapne_fil_som_leser(filsti).map_err(|e| e.to_string())?,
            buf: Vec::new(),
            filsti: filsti.to_string(),
            nr: 0,
        })
    }

    fn neste(&mut self) -> Result<Option<&[u8]>, String> {
        self.buf.clear();
        let lest = self
            .leser
            .read_until(b'\n', &mut self.buf)
            .map_err(|e| format!("Lese-feil i '{}' linje {}: {}", self.filsti, self.nr + 1, e))?;
        if lest == 0 {
            return Ok(None);
        }
        self.nr += 1;
        let mut linje = self.buf.as_slice();
        if let Some(rest) = linje.strip_suffix(b"\n") {
            linje = rest.strip_suffix(b"\r").unwrap_or(rest);
        }
        Ok(Some(linje))
    }
}

/// 128-bits hash av raden uten de ignorerte kolonnene. Feltene kan ikke inneholde
/// `;`, så å skrive `;` mellom dem gir en entydig representasjon.
fn hash_rad(linje: &[u8], ignorer: &[usize]) -> u128 {
    let mut a = DefaultHasher::new();
    let mut b = DefaultHasher::new();
    a.write_u8(0);
    b.write_u8(1);
    if ignorer.is_empty() {
        a.write(linje);
        b.write(linje);
    } else {
        let mut første = true;
        for (i, felt) in linje.split(|&c| c == b';').enumerate() {
            if ignorer.binary_search(&i).is_ok() {
                continue;
            }
            if !første {
                a.write_u8(b';');
                b.write_u8(b';');
            }
            første = false;
            a.write(felt);
            b.write(felt);
        }
    }
    ((a.finish() as u128) << 64) | b.finish() as u128
}

fn sammenlign_uordnet(v: &str, h: &str, inn: &Innstillinger) -> Result<Status, String> {
    let ign = &inn.ignorer_kolonner;
    let mut lv = Linjeleser::aapne(v)?;
    let mut lh = Linjeleser::aapne(h)?;
    // Antall i venstre minus antall i høyre, per rad.
    let mut diff: HashMap<u128, i64> = HashMap::new();

    // Rask vei: like linjer i samme rekkefølge trenger ikke lagres.
    loop {
        let a = lv.neste()?.map(|l| hash_rad(l, ign));
        let b = lh.neste()?.map(|l| hash_rad(l, ign));
        match (a, b) {
            (None, None) => return Ok(Status::Like),
            (Some(x), Some(y)) if x == y => {}
            (a, b) => {
                if let Some(x) = a {
                    *diff.entry(x).or_default() += 1;
                }
                if let Some(y) = b {
                    *diff.entry(y).or_default() -= 1;
                }
                break;
            }
        }
    }
    while let Some(l) = lv.neste()? {
        *diff.entry(hash_rad(l, ign)).or_default() += 1;
    }
    while let Some(l) = lh.neste()? {
        *diff.entry(hash_rad(l, ign)).or_default() -= 1;
    }
    diff.retain(|_, n| *n != 0);
    if diff.is_empty() {
        return Ok(Status::Like);
    }

    let mut gjenstår_v = HashMap::new();
    let mut gjenstår_h = HashMap::new();
    for (hash, n) in diff {
        if n > 0 {
            gjenstår_v.insert(hash, n as u64);
        } else {
            gjenstår_h.insert(hash, n.unsigned_abs());
        }
    }
    let bare_venstre = gjenstår_v.values().sum();
    let bare_hoyre = gjenstår_h.values().sum();

    Ok(Status::Ulike(Forskjell {
        rader_venstre: lv.nr,
        rader_hoyre: lh.nr,
        detaljer: Detaljer::Uordnet {
            bare_venstre,
            bare_hoyre,
            eksempler_venstre: finn_eksempler(v, gjenstår_v, inn)?,
            eksempler_hoyre: finn_eksempler(h, gjenstår_h, inn)?,
        },
    }))
}

/// Leser fila på nytt og henter de første radene som bare finnes på denne siden.
fn finn_eksempler(
    filsti: &str,
    mut gjenstår: HashMap<u128, u64>,
    inn: &Innstillinger,
) -> Result<Vec<Linje>, String> {
    let mut eksempler = Vec::new();
    if inn.maks_eksempler == 0 || gjenstår.is_empty() {
        return Ok(eksempler);
    }
    let mut leser = Linjeleser::aapne(filsti)?;
    let mut nr = 0;
    while let Some(l) = leser.neste()? {
        nr += 1;
        if let Some(n) = gjenstår.get_mut(&hash_rad(l, &inn.ignorer_kolonner))
            && *n > 0
        {
            *n -= 1;
            eksempler.push(Linje {
                nr,
                innhold: l.to_vec(),
            });
            if eksempler.len() >= inn.maks_eksempler {
                break;
            }
        }
    }
    Ok(eksempler)
}

fn sammenlign_ordnet(v: &str, h: &str, inn: &Innstillinger) -> Result<Status, String> {
    let ign = &inn.ignorer_kolonner;
    let mut lv = Linjeleser::aapne(v)?;
    let mut lh = Linjeleser::aapne(h)?;
    let mut ulike_linjer = 0;
    let mut eksempler = Vec::new();

    for linjenr in 1.. {
        let a = lv.neste()?;
        let b = lh.neste()?;
        match (a, b) {
            (None, None) => break,
            (Some(x), Some(y)) if hash_rad(x, ign) == hash_rad(y, ign) => {}
            (x, y) => {
                ulike_linjer += 1;
                if eksempler.len() < inn.maks_eksempler {
                    eksempler.push(LinjeAvvik {
                        nr: linjenr,
                        venstre: x.map(<[u8]>::to_vec),
                        hoyre: y.map(<[u8]>::to_vec),
                    });
                }
            }
        }
    }

    if ulike_linjer == 0 {
        return Ok(Status::Like);
    }
    Ok(Status::Ulike(Forskjell {
        rader_venstre: lv.nr,
        rader_hoyre: lh.nr,
        detaljer: Detaljer::Ordnet {
            ulike_linjer,
            eksempler,
        },
    }))
}

fn rader(n: u64) -> String {
    if n == 1 {
        "1 rad".to_string()
    } else {
        format!("{} rader", n)
    }
}

fn filer(n: u64) -> String {
    if n == 1 {
        "1 fil".to_string()
    } else {
        format!("{} filer", n)
    }
}

fn linjer(n: u64) -> String {
    if n == 1 {
        "1 linje".to_string()
    } else {
        format!("{} linjer", n)
    }
}

pub fn skriv_rapport(
    ut: &mut impl Write,
    resultater: &[Resultat],
    feil: &[String],
    venstre: &str,
    hoyre: &str,
    inn: &Innstillinger,
) -> io::Result<()> {
    if !inn.ignorer_kolonner.is_empty() {
        let k: Vec<String> = inn
            .ignorer_kolonner
            .iter()
            .map(ToString::to_string)
            .collect();
        writeln!(ut, "Ignorerer kolonne {}.", k.join(", "))?;
    }
    for f in feil {
        writeln!(ut, "❌ {}", f)?;
    }

    let (mut like, mut ulike, mut bare_v, mut bare_h, mut lesefeil) = (0u64, 0u64, 0, 0, 0u64);
    for r in resultater {
        match &r.status {
            Status::Like => like += 1,
            Status::BareVenstre => {
                bare_v += 1;
                writeln!(ut, "❌ {} finnes bare i '{}'.", r.navn, venstre)?;
            }
            Status::BareHoyre => {
                bare_h += 1;
                writeln!(ut, "❌ {} finnes bare i '{}'.", r.navn, hoyre)?;
            }
            Status::Feil(e) => {
                lesefeil += 1;
                writeln!(ut, "❌ {}: {}", r.navn, e)?;
            }
            Status::Ulike(f) => {
                ulike += 1;
                skriv_forskjell(ut, &r.navn, f, venstre, hoyre)?;
            }
        }
    }

    let sammenlignet = like + ulike + lesefeil;
    let alt_likt = ulike + bare_v + bare_h + lesefeil == 0 && feil.is_empty();
    // Ved to enkeltfiler sier detaljene alt; gruppe- og totallinjer blir bare støy.
    if resultater.len() == 1 && feil.is_empty() {
        if alt_likt {
            writeln!(ut, "✅ Filene er like.")?;
        }
        return Ok(());
    }
    skriv_grupper(ut, resultater)?;
    if alt_likt {
        return Ok(());
    }
    write!(
        ut,
        "Sammenlignet {} filpar: {} like, {} ulike",
        sammenlignet, like, ulike
    )?;
    if lesefeil > 0 {
        write!(ut, ", {} kunne ikke leses", lesefeil)?;
    }
    writeln!(ut, ".")?;
    if bare_v > 0 {
        writeln!(ut, "{} finnes bare i '{}'.", filer(bare_v), venstre)?;
    }
    if bare_h > 0 {
        writeln!(ut, "{} finnes bare i '{}'.", filer(bare_h), hoyre)?;
    }
    Ok(())
}

/// Navnet på gruppa en fil hører til: filnavnet uten UUID, filendelse og
/// avsluttende tall og skilletegn. `hbf_stat_noe12-<uuid>.csv.gz` gir `hbf_stat_noe`.
fn gruppenavn(navn: &str) -> String {
    let normalisert = normaliser_filnavn(navn);
    let uten_endelse = normalisert.strip_suffix(".csv").unwrap_or(&normalisert);
    let gruppe = uten_endelse
        .trim_end_matches(|c: char| c.is_ascii_digit() || matches!(c, '-' | '_' | '.' | '*'));
    if gruppe.is_empty() {
        uten_endelse.to_string()
    } else {
        gruppe.to_string()
    }
}

/// Skriver én oppsummeringslinje per gruppe av filer, i rekkefølgen gruppene
/// først dukker opp (filene er allerede sortert på navn).
fn skriv_grupper(ut: &mut impl Write, resultater: &[Resultat]) -> io::Result<()> {
    let mut grupper: Vec<(String, u64, u64)> = Vec::new();
    for r in resultater {
        let navn = gruppenavn(&r.navn);
        let indeks = match grupper.iter().position(|(g, _, _)| *g == navn) {
            Some(i) => i,
            None => {
                grupper.push((navn, 0, 0));
                grupper.len() - 1
            }
        };
        grupper[indeks].1 += 1;
        if r.status == Status::Like {
            grupper[indeks].2 += 1;
        }
    }

    for (gruppe, totalt, like) in grupper {
        let ord = if totalt == 1 { "fil" } else { "filer" };
        if like == totalt && totalt == 1 {
            writeln!(ut, "✅ 1 {} fil er lik.", gruppe)?;
        } else if like == totalt {
            writeln!(ut, "✅ Alle {} {} filer er like.", totalt, gruppe)?;
        } else {
            writeln!(ut, "❌ {} av {} {} {} er like.", like, totalt, gruppe, ord)?;
        }
    }
    Ok(())
}

fn skriv_forskjell(
    ut: &mut impl Write,
    navn: &str,
    f: &Forskjell,
    venstre: &str,
    hoyre: &str,
) -> io::Result<()> {
    write!(
        ut,
        "❌ {} er ulik ({} i '{}', {} i '{}')",
        navn,
        rader(f.rader_venstre),
        venstre,
        rader(f.rader_hoyre),
        hoyre
    )?;
    match &f.detaljer {
        Detaljer::Uordnet {
            bare_venstre,
            bare_hoyre,
            eksempler_venstre,
            eksempler_hoyre,
        } => {
            writeln!(ut, ":")?;
            for (antall, side, tegn, eksempler) in [
                (*bare_venstre, venstre, '-', eksempler_venstre),
                (*bare_hoyre, hoyre, '+', eksempler_hoyre),
            ] {
                if antall == 0 {
                    continue;
                }
                writeln!(ut, "   {} finnes bare i '{}':", rader(antall), side)?;
                for l in eksempler {
                    write!(ut, "     {} linje {}: ", tegn, l.nr)?;
                    ut.write_all(&l.innhold)?;
                    writeln!(ut)?;
                }
                let resten = antall - eksempler.len() as u64;
                if resten > 0 {
                    writeln!(ut, "     ... og {} til", rader(resten))?;
                }
            }
        }
        Detaljer::Ordnet {
            ulike_linjer,
            eksempler,
        } => {
            writeln!(ut, ", {} er forskjellige:", linjer(*ulike_linjer))?;
            for avvik in eksempler {
                writeln!(ut, "   linje {}:", avvik.nr)?;
                for (tegn, innhold) in [('-', &avvik.venstre), ('+', &avvik.hoyre)] {
                    write!(ut, "     {} ", tegn)?;
                    match innhold {
                        Some(l) => ut.write_all(l)?,
                        None => write!(ut, "(finnes ikke)")?,
                    }
                    writeln!(ut)?;
                }
            }
            let resten = ulike_linjer - eksempler.len() as u64;
            if resten > 0 {
                writeln!(ut, "   ... og {} til", linjer(resten))?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::fs::{self, File};
    use tempfile::tempdir;

    fn skriv(mappe: &Path, navn: &str, innhold: &[u8]) -> String {
        let sti = mappe.join(navn);
        File::create(&sti).unwrap().write_all(innhold).unwrap();
        sti.to_string_lossy().to_string()
    }

    fn skriv_gz(mappe: &Path, navn: &str, innhold: &[u8]) -> String {
        let sti = mappe.join(navn);
        let mut enkoder = GzEncoder::new(File::create(&sti).unwrap(), Compression::default());
        enkoder.write_all(innhold).unwrap();
        enkoder.finish().unwrap();
        sti.to_string_lossy().to_string()
    }

    fn standard() -> Innstillinger {
        Innstillinger::new(vec![], false, 5)
    }

    fn sammenlign(v: &[u8], h: &[u8], inn: &Innstillinger) -> Status {
        let mappe = tempdir().unwrap();
        let a = skriv(mappe.path(), "a.csv", v);
        let b = skriv(mappe.path(), "b.csv", h);
        if inn.streng_rekkefolge {
            sammenlign_ordnet(&a, &b, inn).unwrap()
        } else {
            sammenlign_uordnet(&a, &b, inn).unwrap()
        }
    }

    fn linje(nr: u64, s: &str) -> Linje {
        Linje {
            nr,
            innhold: s.as_bytes().to_vec(),
        }
    }

    fn avvik(nr: u64, v: Option<&str>, h: Option<&str>) -> LinjeAvvik {
        LinjeAvvik {
            nr,
            venstre: v.map(|s| s.as_bytes().to_vec()),
            hoyre: h.map(|s| s.as_bytes().to_vec()),
        }
    }

    #[test]
    fn like_filer_er_like() {
        let s = sammenlign(b"id;b\n1;2\n", b"id;b\n1;2\n", &standard());
        assert_eq!(s, Status::Like);
    }

    #[test]
    fn rekkefølge_ignoreres_som_standard() {
        let s = sammenlign(b"id;b\n1;2\n3;4\n", b"id;b\n3;4\n1;2\n", &standard());
        assert_eq!(s, Status::Like);
    }

    #[test]
    fn crlf_og_manglende_linjeskift_er_likt() {
        let s = sammenlign(b"1;2\r\n3;4\r\n", b"1;2\n3;4", &standard());
        assert_eq!(s, Status::Like);
    }

    #[test]
    fn duplikater_telles() {
        let s = sammenlign(b"h\n1\n1\n2\n", b"h\n1\n2\n2\n", &standard());
        assert_eq!(
            s,
            Status::Ulike(Forskjell {
                rader_venstre: 4,
                rader_hoyre: 4,
                detaljer: Detaljer::Uordnet {
                    bare_venstre: 1,
                    bare_hoyre: 1,
                    eksempler_venstre: vec![linje(2, "1")],
                    eksempler_hoyre: vec![linje(3, "2")],
                },
            })
        );
    }

    #[test]
    fn ekstra_rad_i_høyre() {
        let s = sammenlign(b"h\n1\n", b"h\n1\n2\n", &standard());
        assert_eq!(
            s,
            Status::Ulike(Forskjell {
                rader_venstre: 2,
                rader_hoyre: 3,
                detaljer: Detaljer::Uordnet {
                    bare_venstre: 0,
                    bare_hoyre: 1,
                    eksempler_venstre: vec![],
                    eksempler_hoyre: vec![linje(3, "2")],
                },
            })
        );
    }

    #[test]
    fn antall_eksempler_begrenses() {
        let inn = Innstillinger::new(vec![], false, 2);
        let s = sammenlign(b"a\nb\nc\nd\n", b"", &inn);
        let Status::Ulike(Forskjell {
            detaljer:
                Detaljer::Uordnet {
                    bare_venstre,
                    eksempler_venstre,
                    ..
                },
            ..
        }) = s
        else {
            panic!("{:?}", s);
        };
        assert_eq!(bare_venstre, 4);
        assert_eq!(eksempler_venstre, vec![linje(1, "a"), linje(2, "b")]);
    }

    #[test]
    fn ignorerte_kolonner_tas_ikke_med() {
        let inn = Innstillinger::new(vec![2, 0], false, 5);
        let s = sammenlign(
            b"tid;id;kjoring;belop\n10:00;1;aaa;5\n",
            b"tid;id;kjoring;belop\n11:30;1;bbb;5\n",
            &inn,
        );
        assert_eq!(s, Status::Like);

        let s = sammenlign(b"10:00;1;aaa;5\n", b"11:30;1;bbb;6\n", &inn);
        assert!(matches!(s, Status::Ulike(_)), "{:?}", s);
    }

    #[test]
    fn ignorert_kolonne_slår_ikke_sammen_naboer() {
        // Uten ';' mellom feltene ville "1;23" og "12;3" blitt like.
        let inn = Innstillinger::new(vec![0], false, 5);
        let s = sammenlign(b"x;1;23\n", b"y;12;3\n", &inn);
        assert!(matches!(s, Status::Ulike(_)), "{:?}", s);
    }

    #[test]
    fn streng_rekkefølge_finner_omstokking() {
        let inn = Innstillinger::new(vec![], true, 5);
        let s = sammenlign(b"h\n1\n2\n", b"h\n2\n1\n", &inn);
        assert_eq!(
            s,
            Status::Ulike(Forskjell {
                rader_venstre: 3,
                rader_hoyre: 3,
                detaljer: Detaljer::Ordnet {
                    ulike_linjer: 2,
                    eksempler: vec![
                        avvik(2, Some("1"), Some("2")),
                        avvik(3, Some("2"), Some("1")),
                    ],
                },
            })
        );
    }

    #[test]
    fn streng_rekkefølge_med_ulik_lengde() {
        let inn = Innstillinger::new(vec![], true, 5);
        let s = sammenlign(b"h\n1\n", b"h\n1\n2\n", &inn);
        let Status::Ulike(Forskjell {
            detaljer: Detaljer::Ordnet { eksempler, .. },
            ..
        }) = s
        else {
            panic!("{:?}", s);
        };
        assert_eq!(eksempler, vec![avvik(3, None, Some("2"))]);
    }

    #[test]
    fn gz_og_csv_sammenlignes_utpakket() {
        let mappe = tempdir().unwrap();
        let a = skriv_gz(mappe.path(), "a.csv.gz", b"h\n1\n");
        let b = skriv(mappe.path(), "b.csv", b"h\n1\n");
        assert_eq!(
            sammenlign_uordnet(&a, &b, &standard()).unwrap(),
            Status::Like
        );
    }

    #[test]
    fn normaliserer_uuid_og_gz() {
        assert_eq!(
            normaliser_filnavn("premie12-d9f47a69-e85e-42a0-9686-151835F38ACB.csv.gz"),
            "premie12-*.csv"
        );
        assert_eq!(normaliser_filnavn("fil1.csv"), "fil1.csv");
    }

    #[test]
    fn naturlig_sortering() {
        let mut navn = vec!["fil10.csv", "fil2.csv", "fil1.csv", "fil002.csv", "a.csv"];
        navn.sort_by(|a, b| naturlig_rekkefolge(a, b));
        assert_eq!(
            navn,
            vec!["a.csv", "fil1.csv", "fil2.csv", "fil002.csv", "fil10.csv"]
        );
    }

    #[test]
    fn parer_filer_i_mapper() {
        let rot = tempdir().unwrap();
        let (v, h) = (rot.path().join("v"), rot.path().join("h"));
        fs::create_dir(&v).unwrap();
        fs::create_dir(&h).unwrap();
        skriv(&v, "fil1-11111111-1111-1111-1111-111111111111.csv.gz", b"");
        skriv(&h, "fil1-22222222-2222-2222-2222-222222222222.csv.gz", b"");
        skriv(&v, "fil10.csv", b"");
        skriv(&h, "fil10.csv", b"");
        skriv(&v, "fil2.csv", b"");
        skriv(&h, "fil3.csv", b"");
        skriv(&v, "operasjoner.log", b"");
        skriv(&h, ".skjult.csv", b"");

        let (par, feil) = finn_filpar(v.to_str().unwrap(), h.to_str().unwrap()).unwrap();
        assert!(feil.is_empty(), "{:?}", feil);
        let oversikt: Vec<_> = par
            .iter()
            .map(|p| (p.navn.as_str(), p.venstre.is_some(), p.hoyre.is_some()))
            .collect();
        assert_eq!(
            oversikt,
            vec![
                (
                    "fil1-11111111-1111-1111-1111-111111111111.csv.gz",
                    true,
                    true
                ),
                ("fil2.csv", true, false),
                ("fil3.csv", false, true),
                ("fil10.csv", true, true),
            ]
        );
    }

    #[test]
    fn tvetydige_filnavn_rapporteres() {
        let rot = tempdir().unwrap();
        let (v, h) = (rot.path().join("v"), rot.path().join("h"));
        fs::create_dir(&v).unwrap();
        fs::create_dir(&h).unwrap();
        skriv(&v, "a.csv", b"");
        skriv(&v, "a.csv.gz", b"");
        skriv(&h, "a.csv", b"");

        let (par, feil) = finn_filpar(v.to_str().unwrap(), h.to_str().unwrap()).unwrap();
        assert_eq!(feil.len(), 1);
        assert!(feil[0].contains("a.csv, a.csv.gz"), "{}", feil[0]);
        assert!(par[0].venstre.is_none());
    }

    #[test]
    fn fil_mot_mappe_er_feil() {
        let rot = tempdir().unwrap();
        let fil = skriv(rot.path(), "a.csv", b"");
        assert!(finn_filpar(&fil, rot.path().to_str().unwrap()).is_err());
        assert!(finn_filpar(&fil, "finnes/ikke").is_err());
    }

    #[test]
    fn rapport_for_ulike_filer() {
        let resultater = vec![
            Resultat {
                navn: "fil1.csv".into(),
                status: Status::Like,
            },
            Resultat {
                navn: "fil2.csv".into(),
                status: Status::Ulike(Forskjell {
                    rader_venstre: 3,
                    rader_hoyre: 3,
                    detaljer: Detaljer::Uordnet {
                        bare_venstre: 2,
                        bare_hoyre: 1,
                        eksempler_venstre: vec![linje(2, "1;5")],
                        eksempler_hoyre: vec![linje(3, "1;6")],
                    },
                }),
            },
            Resultat {
                navn: "fil3.csv".into(),
                status: Status::BareHoyre,
            },
        ];
        let inn = Innstillinger::new(vec![4], false, 1);
        let mut ut = Vec::new();
        skriv_rapport(&mut ut, &resultater, &[], "gammel", "ny", &inn).unwrap();
        assert_eq!(
            String::from_utf8(ut).unwrap(),
            "Ignorerer kolonne 4.\n\
             ❌ fil2.csv er ulik (3 rader i 'gammel', 3 rader i 'ny'):\n   \
             2 rader finnes bare i 'gammel':\n     \
             - linje 2: 1;5\n     \
             ... og 1 rad til\n   \
             1 rad finnes bare i 'ny':\n     \
             + linje 3: 1;6\n\
             ❌ fil3.csv finnes bare i 'ny'.\n\
             ❌ 1 av 3 fil filer er like.\n\
             Sammenlignet 2 filpar: 1 like, 1 ulike.\n\
             1 fil finnes bare i 'ny'.\n"
        );
    }

    #[test]
    fn gruppenavn_uten_tall_uuid_og_endelse() {
        assert_eq!(
            gruppenavn("hbf_stat_noe12-d9f47a69-e85e-42a0-9686-151835f38acb.csv.gz"),
            "hbf_stat_noe"
        );
        assert_eq!(gruppenavn("feilmelding_271.csv"), "feilmelding");
        assert_eq!(gruppenavn("data.csv"), "data");
        assert_eq!(gruppenavn("2025.csv"), "2025");
    }

    #[test]
    fn rapport_per_gruppe_når_alt_er_likt() {
        let mut resultater = Vec::new();
        for i in 1..=3 {
            resultater.push(Resultat {
                navn: format!("hbf_stat_noe{}.csv.gz", i),
                status: Status::Like,
            });
            resultater.push(Resultat {
                navn: format!("feilmelding{}.csv.gz", i),
                status: Status::Like,
            });
        }
        resultater.push(Resultat {
            navn: "oppsummering.csv".into(),
            status: Status::Like,
        });
        let mut ut = Vec::new();
        skriv_rapport(&mut ut, &resultater, &[], "v", "h", &standard()).unwrap();
        assert_eq!(
            String::from_utf8(ut).unwrap(),
            "✅ Alle 3 hbf_stat_noe filer er like.\n\
             ✅ Alle 3 feilmelding filer er like.\n\
             ✅ 1 oppsummering fil er lik.\n"
        );
    }

    #[test]
    fn rapport_for_to_ulike_enkeltfiler_har_ingen_oppsummering() {
        let resultater = vec![Resultat {
            navn: "fil2.csv".into(),
            status: Status::Ulike(Forskjell {
                rader_venstre: 1,
                rader_hoyre: 1,
                detaljer: Detaljer::Uordnet {
                    bare_venstre: 1,
                    bare_hoyre: 1,
                    eksempler_venstre: vec![linje(1, "a")],
                    eksempler_hoyre: vec![linje(1, "b")],
                },
            }),
        }];
        let mut ut = Vec::new();
        skriv_rapport(
            &mut ut,
            &resultater,
            &[],
            "fil2.csv",
            "fil3.csv",
            &standard(),
        )
        .unwrap();
        let tekst = String::from_utf8(ut).unwrap();
        assert!(!tekst.contains("Sammenlignet"), "{}", tekst);
        assert!(!tekst.contains("av 1"), "{}", tekst);
    }

    #[test]
    fn rapport_når_alt_er_likt() {
        let resultater = vec![Resultat {
            navn: "a.csv".into(),
            status: Status::Like,
        }];
        let mut ut = Vec::new();
        skriv_rapport(&mut ut, &resultater, &[], "v", "h", &standard()).unwrap();
        assert_eq!(String::from_utf8(ut).unwrap(), "✅ Filene er like.\n");
    }
}
