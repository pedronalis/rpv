//! Series, episode number and title read from a file name.

use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Episode {
    pub serie: Option<String>,
    pub numero: Option<u32>,
    /// The episode title, or the whole file name (without extension) when the name follows
    /// none of the known patterns.
    pub titulo: Option<String>,
}

/// Reads "Nome 18 - Título", "Nome - 18", "[Grupo] Nome - 18 [...]" and "Nome S01E18". Any
/// other name becomes the title, without its extension.
pub fn parse(name: &str) -> Episode {
    let stem = Path::new(name)
        .file_stem()
        .map_or(name.to_owned(), |s| s.to_string_lossy().into_owned());
    let raw = Episode {
        serie: None,
        numero: None,
        titulo: Some(stem.clone()),
    };
    let core = strip_tags(&stem);
    if let Some(episode) = season_episode(core) {
        return episode;
    }
    let parts: Vec<&str> = core.split(" - ").map(str::trim).collect();
    if parts.len() >= 2 && !parts[0].is_empty() {
        // "Nome - 18", "Nome - 18 - Título": checked first, so a series whose name ends in a
        // number ("Mob Psycho 100 - 05") keeps it.
        if let Some(numero) = number(parts[1]) {
            return Episode {
                serie: Some(parts[0].to_owned()),
                numero: Some(numero),
                titulo: title(&parts[2..]),
            };
        }
        // "Nome 18 - Título".
        if let Some((serie, last)) = parts[0].rsplit_once(' ')
            && let Some(numero) = number(last)
            && !serie.trim().is_empty()
        {
            return Episode {
                serie: Some(serie.trim().to_owned()),
                numero: Some(numero),
                titulo: title(&parts[1..]),
            };
        }
        // "Nome - Subtítulo - 01": the series runs up to the first number past it.
        if let Some(at) = (2..parts.len()).find(|&i| number(parts[i]).is_some()) {
            return Episode {
                serie: Some(parts[..at].join(" - ")),
                numero: number(parts[at]),
                titulo: title(&parts[at + 1..]),
            };
        }
    }
    dotted_film(core).unwrap_or(raw)
}

/// "From.Beyond.1986.Uncut.1080p" is "From Beyond (1986)": a dotted name, its year, release
/// tokens after it.
fn dotted_film(core: &str) -> Option<Episode> {
    if core.contains(' ') {
        return None;
    }
    let tokens: Vec<&str> = core.split('.').collect();
    let at = (1..tokens.len().saturating_sub(1)).find(|&i| {
        tokens[i].len() == 4
            && tokens[i].bytes().all(|b| b.is_ascii_digit())
            && (1900..2100).contains(&tokens[i].parse::<u32>().unwrap_or(0))
    })?;
    Some(Episode {
        serie: None,
        numero: None,
        titulo: Some(format!("{} ({})", tokens[..at].join(" "), tokens[at])),
    })
}

/// Drops release-group and quality tags: leading and trailing `[...]` and `(...)` groups.
fn strip_tags(mut s: &str) -> &str {
    loop {
        let t = s.trim();
        let pairs = [('[', ']'), ('(', ')')];
        if let Some(&(_, close)) = pairs.iter().find(|(open, _)| t.starts_with(*open))
            && let Some(end) = t.find(close)
            && end + 1 < t.len()
        {
            s = &t[end + 1..];
            continue;
        }
        if let Some(&(open, _)) = pairs.iter().find(|(_, close)| t.ends_with(*close))
            && let Some(start) = t.rfind(open)
            && start > 0
        {
            s = &t[..start];
            continue;
        }
        return t;
    }
}

/// An episode number: one to four digits, optionally followed by a version (`18v2`).
fn number(token: &str) -> Option<u32> {
    let digits = token.split_once(['v', 'V']).map_or(token, |(d, v)| {
        if !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()) {
            d
        } else {
            token
        }
    });
    if (1..=4).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()) {
        digits.parse().ok()
    } else {
        None
    }
}

fn title(parts: &[&str]) -> Option<String> {
    let title = parts.join(" - ");
    (!title.trim().is_empty()).then(|| title.trim().to_owned())
}

/// "Nome S01E18", "Nome.S01E18.Título.1080p", "Nome S01E18 - Título".
fn season_episode(core: &str) -> Option<Episode> {
    let bytes = core.as_bytes();
    for at in 0..bytes.len() {
        if !bytes[at].eq_ignore_ascii_case(&b's')
            || (at > 0 && bytes[at - 1].is_ascii_alphanumeric())
        {
            continue;
        }
        let season = digits(bytes, at + 1);
        if season == 0 || season > 2 {
            continue;
        }
        let e = at + 1 + season;
        if e >= bytes.len() || !bytes[e].eq_ignore_ascii_case(&b'e') {
            continue;
        }
        let count = digits(bytes, e + 1);
        if count == 0 || count > 4 {
            continue;
        }
        let end = e + 1 + count;
        if end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
            continue;
        }
        let clean = |s: &str| {
            s.replace(['.', '_'], " ")
                .trim_matches([' ', '-'])
                .to_owned()
        };
        let serie = clean(&core[..at]);
        let rest = core[end..].trim_start();
        let titulo = rest
            .strip_prefix("- ")
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty());
        return Some(Episode {
            serie: (!serie.is_empty()).then_some(serie),
            numero: core[e + 1..end].parse().ok(),
            titulo,
        });
    }
    None
}

fn digits(bytes: &[u8], from: usize) -> usize {
    bytes[from.min(bytes.len())..]
        .iter()
        .take_while(|b| b.is_ascii_digit())
        .count()
}

/// [`parse`] of the file name at `path`. A name that starts with its number ("03 - Título")
/// takes the series from its folder, without tags, passing over season folders ("S1").
pub fn of_path(path: &Path) -> Episode {
    let name = path
        .file_name()
        .map_or(String::new(), |n| n.to_string_lossy().into_owned());
    let episode = parse(&name);
    if episode.serie.is_some() {
        return episode;
    }
    let stem = Path::new(&name)
        .file_stem()
        .map_or(name.clone(), |s| s.to_string_lossy().into_owned());
    let parts: Vec<&str> = strip_tags(&stem).split(" - ").map(str::trim).collect();
    match number(parts[0]) {
        Some(numero) if parts.len() >= 2 => Episode {
            serie: folder_series(path),
            numero: Some(numero),
            titulo: title(&parts[1..]),
        },
        _ => episode,
    }
}

/// The series a folder names: "Black Clover [WEBRip 1080p]" is "Black Clover"; "S1",
/// "Season 2" and "Temporada 3" give their parent's name.
fn folder_series(path: &Path) -> Option<String> {
    for folder in path.ancestors().skip(1) {
        let name = folder.file_name()?.to_string_lossy();
        let name = strip_tags(&name);
        let lower = name.to_lowercase();
        let season = ["s", "season ", "temporada "].iter().any(|prefix| {
            lower
                .strip_prefix(prefix)
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        });
        if !season && !name.is_empty() {
            return Some(name.to_owned());
        }
    }
    None
}

/// How many of `files` are numbered episodes of `serie`; `None` when no file is.
pub fn total(serie: &str, files: &[std::path::PathBuf]) -> Option<u32> {
    let count = files
        .iter()
        .map(|f| of_path(f))
        .filter(|e| {
            e.numero.is_some()
                && e.serie
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(serie))
        })
        .count();
    (count > 0).then_some(count as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ep(serie: &str, numero: u32, titulo: Option<&str>) -> Episode {
        Episode {
            serie: Some(serie.into()),
            numero: Some(numero),
            titulo: titulo.map(Into::into),
        }
    }

    #[test]
    fn the_four_naming_patterns() {
        assert_eq!(
            parse("Bokurano 18 - Realidade.mkv"),
            ep("Bokurano", 18, Some("Realidade"))
        );
        assert_eq!(parse("Bokurano - 18.mkv"), ep("Bokurano", 18, None));
        assert_eq!(
            parse("[SubsPlease] Sousou no Frieren - 18 (1080p) [A1B2C3D4].mkv"),
            ep("Sousou no Frieren", 18, None)
        );
        assert_eq!(
            parse("[Grupo] Nome - 18v2 [BD 1080p].mkv"),
            ep("Nome", 18, None)
        );
        assert_eq!(parse("Nome S01E18.mkv"), ep("Nome", 18, None));
        assert_eq!(
            parse("The.Wire.S03E07.Back.Burners.1080p.mkv"),
            ep("The Wire", 7, None)
        );
        assert_eq!(
            parse("Nome s02e05 - O Retorno.mkv"),
            ep("Nome", 5, Some("O Retorno"))
        );
    }

    #[test]
    fn a_series_ending_in_a_number_keeps_it() {
        assert_eq!(
            parse("Mob Psycho 100 - 05.mkv"),
            ep("Mob Psycho 100", 5, None)
        );
        assert_eq!(
            parse("Bokurano 18 - Realidade - Parte 2.mkv"),
            ep("Bokurano", 18, Some("Realidade - Parte 2"))
        );
    }

    #[test]
    fn a_subtitled_series_keeps_its_number_and_drops_the_tags() {
        assert_eq!(
            parse(
                "[Erai-raws] Ao Ashi - Aoi Ashi Ashita e no Ippo Daihyou Senbatsu-hen Tokubetsu \
                 Henshuu Ban - 01 [1080p CR WEB-DL AVC AAC][Multiple Subtitle][Portuguese(Brazil) \
                 English][32FABDD4].mkv"
            ),
            ep(
                "Ao Ashi - Aoi Ashi Ashita e no Ippo Daihyou Senbatsu-hen Tokubetsu Henshuu Ban",
                1,
                None
            )
        );
        assert_eq!(
            parse("Nome - Arco Final - 03 - O Fim.mkv"),
            ep("Nome - Arco Final", 3, Some("O Fim"))
        );
    }

    #[test]
    fn a_dotted_film_name_reads_as_title_and_year() {
        let film = |t: &str| Episode {
            serie: None,
            numero: None,
            titulo: Some(t.into()),
        };
        assert_eq!(
            parse(
                "From.Beyond.1986.Uncut.RM4k.VS.1080p.BluRay.x265.hevc.10bit.AAC.4.0.commentary-HeVK.mkv"
            ),
            film("From Beyond (1986)")
        );
        assert_eq!(
            parse("The.Third.Man.1949.1080p.Blu-ray.Remux.AVC.FLAC1.0-CiNEPHiLES.mkv"),
            film("The Third Man (1949)")
        );
        assert_eq!(parse("Filme.2019.mkv"), film("Filme.2019"));
    }

    #[test]
    fn other_names_fall_back_to_the_bare_file_name() {
        let raw = |t: &str| Episode {
            serie: None,
            numero: None,
            titulo: Some(t.into()),
        };
        assert_eq!(parse("Blade Runner 2049.mkv"), raw("Blade Runner 2049"));
        assert_eq!(parse("Filme (2019).mp4"), raw("Filme (2019)"));
        assert_eq!(parse("abertura.mkv"), raw("abertura"));
        assert_eq!(parse("Nome - Especial.mkv"), raw("Nome - Especial"));
        assert_eq!(parse("Nome - 12345.mkv"), raw("Nome - 12345"));
        assert_eq!(parse("Classics.mkv"), raw("Classics"));
    }

    #[test]
    fn a_name_that_starts_with_the_number_takes_the_series_from_its_folder() {
        assert_eq!(
            of_path(Path::new(
                "/run/media/pedro/LaCIE NTFS/Animes/Black Clover [WEBRip 1080p] [Dual-Audio]/\
                 03 - Para a Capital Real do Reino de Clover!.mkv"
            )),
            ep(
                "Black Clover",
                3,
                Some("Para a Capital Real do Reino de Clover!")
            )
        );
        assert_eq!(
            of_path(Path::new(
                "/m/Séries/Ao Ashi/S1/[Erai-raws] Ao Ashi - 01 [1080p].mkv"
            )),
            ep("Ao Ashi", 1, None)
        );
        assert_eq!(
            of_path(Path::new("/m/Séries/Nome/Season 2/05 - O Retorno.mkv")),
            ep("Nome", 5, Some("O Retorno"))
        );
        // Neither a number first nor a known pattern: the bare name, as before.
        assert_eq!(
            of_path(Path::new("/m/Filmes/Blade Runner 2049.mkv")),
            parse("Blade Runner 2049.mkv")
        );
        assert_eq!(of_path(Path::new("05 - Solto.mkv")).serie, None);
    }

    #[test]
    fn total_counts_numbered_episodes_of_the_same_series() {
        let files: Vec<std::path::PathBuf> = [
            "Bokurano 01 - O Jogo.mkv",
            "Bokurano 02 - Zearth.mkv",
            "bokurano - 03.mkv",
            "Bokurano Extra.mkv",
            "Outra 01 - X.mkv",
        ]
        .iter()
        .map(Into::into)
        .collect();
        assert_eq!(total("Bokurano", &files), Some(3));
        assert_eq!(total("Nada", &files), None);
    }
}
