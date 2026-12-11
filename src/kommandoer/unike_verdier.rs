use indicatif::{ProgressBar, ProgressStyle};
use rayon::prelude::*;
use std::collections::HashMap;
use std::error::Error;
use std::io::{self, Write};

use super::io_utils::aapne_fil_som_leser;

pub struct UnikeVerdier {
    pub verdier: Vec<(Vec<u8>, u64)>,
    pub antall_lest: usize,
    pub feil: Vec<String>,
}

pub fn unike_verdier(kolonne_nr: usize, filstier: &[String]) -> UnikeVerdier {
    let pb = ProgressBar::new(filstier.len() as u64);
    pb.set_style(
        ProgressStyle::with_template(
            "{spinner:.blue} [{elapsed_precise}] {bar:30.green/black} {pos}/{len} ({percent}%)",
        )
        .unwrap()
        .progress_chars("█▇▆▅▄▃▂▁  "),
    );

    let resultater: Vec<Result<HashMap<Vec<u8>, u64>, String>> = filstier
        .par_iter()
        .map(|filsti| {
            let res = tell_verdier_i_fil(kolonne_nr, filsti).map_err(|e| e.to_string());
            pb.inc(1);
            res
        })
        .collect();
    pb.finish_and_clear();

    let mut totalt: HashMap<Vec<u8>, u64> = HashMap::new();
    let mut antall_lest = 0;
    let mut feil = Vec::new();
    for resultat in resultater {
        match resultat {
            Ok(telling) => {
                antall_lest += 1;
                for (verdi, antall) in telling {
                    *totalt.entry(verdi).or_default() += antall;
                }
            }
            Err(e) => feil.push(e),
        }
    }

    let mut verdier: Vec<(Vec<u8>, u64)> = totalt.into_iter().collect();
    verdier.sort_unstable_by(|a, b| a.0.cmp(&b.0));

    UnikeVerdier {
        verdier,
        antall_lest,
        feil,
    }
}

fn tell_verdier_i_fil(
    kolonne_nr: usize,
    filsti: &str,
) -> Result<HashMap<Vec<u8>, u64>, Box<dyn Error>> {
    let mut leser = aapne_fil_som_leser(filsti)?;
    let mut telling: HashMap<Vec<u8>, u64> = HashMap::new();
    let mut linje = Vec::new();

    for linjenr in 1.. {
        linje.clear();
        let lest = leser
            .read_until(b'\n', &mut linje)
            .map_err(|e| format!("Lese-feil i '{}' linje {}: {}", filsti, linjenr, e))?;
        if lest == 0 {
            break;
        }
        let mut uten_linjeskift = linje.as_slice();
        if let Some(rest) = uten_linjeskift.strip_suffix(b"\n") {
            uten_linjeskift = rest.strip_suffix(b"\r").unwrap_or(rest);
        }

        let verdi = uten_linjeskift
            .split(|&b| b == b';')
            .nth(kolonne_nr)
            .unwrap_or(&[]);

        match telling.get_mut(verdi) {
            Some(antall) => *antall += 1,
            None => {
                telling.insert(verdi.to_vec(), 1);
            }
        }
    }

    Ok(telling)
}

/// Skriver verdiene én per linje. Med `med_antall` skrives en tabell med overskrift,
/// der antallet står høyrejustert foran verdien, slik at de er lette å skille fra
/// hverandre også når verdiene er tall. Uten `med_antall` er utskriften som `sort | uniq`.
pub fn skriv_unike_verdier(
    ut: &mut impl Write,
    verdier: &[(Vec<u8>, u64)],
    med_antall: bool,
) -> io::Result<()> {
    const ANTALL: &str = "Antall";

    if med_antall {
        let bredde = verdier
            .iter()
            .map(|(_, antall)| antall.to_string().len())
            .max()
            .unwrap_or(0)
            .max(ANTALL.len());
        writeln!(ut, "{:>bredde$}  Verdi", ANTALL)?;
        for (verdi, antall) in verdier {
            write!(ut, "{:>bredde$}  ", antall)?;
            ut.write_all(verdi)?;
            ut.write_all(b"\n")?;
        }
        return ut.flush();
    }

    for (verdi, _) in verdier {
        ut.write_all(verdi)?;
        ut.write_all(b"\n")?;
    }
    ut.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::fs::File;
    use tempfile::tempdir;

    fn skriv(mappe: &std::path::Path, navn: &str, innhold: &[u8]) -> String {
        let sti = mappe.join(navn);
        File::create(&sti).unwrap().write_all(innhold).unwrap();
        sti.to_string_lossy().to_string()
    }

    fn skriv_gz(mappe: &std::path::Path, navn: &str, innhold: &[u8]) -> String {
        let sti = mappe.join(navn);
        let mut enkoder = GzEncoder::new(File::create(&sti).unwrap(), Compression::default());
        enkoder.write_all(innhold).unwrap();
        enkoder.finish().unwrap();
        sti.to_string_lossy().to_string()
    }

    fn som_tekst(resultat: &UnikeVerdier) -> Vec<(String, u64)> {
        resultat
            .verdier
            .iter()
            .map(|(v, n)| (String::from_utf8_lossy(v).to_string(), *n))
            .collect()
    }

    #[test]
    fn finner_unike_verdier_sortert_med_header() {
        let mappe = tempdir().unwrap();
        let fil = skriv(
            mappe.path(),
            "a.csv",
            b"id;avtale;periode\n1;200;202501\n2;100;202501\n3;200;202502\n",
        );
        let r = unike_verdier(1, &[fil]);
        assert_eq!(
            som_tekst(&r),
            vec![
                ("100".to_string(), 1),
                ("200".to_string(), 2),
                ("avtale".to_string(), 1),
            ]
        );
        assert!(r.feil.is_empty());
    }

    #[test]
    fn kolonne_0_er_første_kolonne() {
        let mappe = tempdir().unwrap();
        let fil = skriv(mappe.path(), "a.csv", b"b;x\na;y\nb;z\n");
        let r = unike_verdier(0, &[fil]);
        assert_eq!(
            som_tekst(&r),
            vec![("a".to_string(), 1), ("b".to_string(), 2)]
        );
    }

    #[test]
    fn fletter_på_tvers_av_filer_og_gz() {
        let mappe = tempdir().unwrap();
        let a = skriv(mappe.path(), "a.csv", b"id;status\n1;OK\n2;FEIL\n");
        let b = skriv_gz(mappe.path(), "b.csv.gz", b"id;status\n3;OK\n");
        let r = unike_verdier(1, &[a, b]);
        assert_eq!(
            som_tekst(&r),
            vec![
                ("FEIL".to_string(), 1),
                ("OK".to_string(), 2),
                ("status".to_string(), 2),
            ]
        );
        assert_eq!(r.antall_lest, 2);
    }

    #[test]
    fn manglende_kolonne_og_tomt_felt_gir_tom_verdi() {
        let mappe = tempdir().unwrap();
        let fil = skriv(mappe.path(), "a.csv", b"1;a\n2\n3;\n");
        let r = unike_verdier(1, &[fil]);
        assert_eq!(
            som_tekst(&r),
            vec![("".to_string(), 2), ("a".to_string(), 1)]
        );
    }

    #[test]
    fn håndterer_crlf_og_manglende_linjeskift_til_slutt() {
        let mappe = tempdir().unwrap();
        let fil = skriv(mappe.path(), "a.csv", b"1;a\r\n2;b\r\n3;a");
        let r = unike_verdier(1, &[fil]);
        assert_eq!(
            som_tekst(&r),
            vec![("a".to_string(), 2), ("b".to_string(), 1)]
        );
    }

    #[test]
    fn tåler_ugyldig_utf8() {
        let mappe = tempdir().unwrap();
        // "Bø" i latin1
        let fil = skriv(mappe.path(), "a.csv", b"1;B\xF8\n2;B\xF8\n");
        let r = unike_verdier(1, &[fil]);
        assert_eq!(r.verdier, vec![(b"B\xF8".to_vec(), 2)]);
    }

    #[test]
    fn fil_som_feiler_rapporteres_og_er_ikke_med() {
        let mappe = tempdir().unwrap();
        let ok = skriv(mappe.path(), "ok.csv", b"1;a\n");
        let feil = skriv(mappe.path(), "feil.txt", b"1;b\n");
        let r = unike_verdier(1, &[ok, feil]);
        assert_eq!(som_tekst(&r), vec![("a".to_string(), 1)]);
        assert_eq!(r.antall_lest, 1);
        assert_eq!(r.feil.len(), 1);
        assert!(r.feil[0].contains("feil.txt"), "{}", r.feil[0]);
    }

    #[test]
    fn skriver_uten_antall_som_sort_uniq() {
        let verdier = vec![(b"a".to_vec(), 3), (b"bb".to_vec(), 12)];
        let mut ut = Vec::new();
        skriv_unike_verdier(&mut ut, &verdier, false).unwrap();
        assert_eq!(String::from_utf8(ut).unwrap(), "a\nbb\n");
    }

    #[test]
    fn skriver_tabell_med_overskrift_ved_antall() {
        let verdier = vec![(b"202501".to_vec(), 3), (b"202502".to_vec(), 12)];
        let mut ut = Vec::new();
        skriv_unike_verdier(&mut ut, &verdier, true).unwrap();
        assert_eq!(
            String::from_utf8(ut).unwrap(),
            "antall  verdi\n     3  202501\n    12  202502\n"
        );
    }

    #[test]
    fn antallkolonnen_utvides_for_store_tall() {
        let verdier = vec![(b"a".to_vec(), 1), (b"b".to_vec(), 12345678)];
        let mut ut = Vec::new();
        skriv_unike_verdier(&mut ut, &verdier, true).unwrap();
        assert_eq!(
            String::from_utf8(ut).unwrap(),
            "  antall  verdi\n       1  a\n12345678  b\n"
        );
    }
}
