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
    }
    raw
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

/// How many of `files` are numbered episodes of `serie`; `None` when no file is.
pub fn total(serie: &str, files: &[std::path::PathBuf]) -> Option<u32> {
    let count = files
        .iter()
        .filter_map(|f| f.file_name())
        .map(|n| parse(&n.to_string_lossy()))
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
