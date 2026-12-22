//! The table of the design (63 names), our own cases, and random names.

use crate::parse::*;
use crate::types::Ids;

/// Same line as the prototype printed, so the tables can be compared.
fn show(parsed: Option<Parsed>) -> String {
    let Some(parsed) = parsed else {
        return "skip".into();
    };
    let kind = match parsed.kind {
        Kind::Movie => "movie",
        Kind::Episode => "episode",
        Kind::Unknown => "unknown",
    };
    let title = match parsed.title.as_str() {
        "" => "-",
        title => title,
    };
    let span = |span: Span| {
        if span.first == span.last {
            span.first.to_string()
        } else {
            format!("{}-{}", span.first, span.last)
        }
    };
    let mut out = vec![kind.to_owned(), title.to_owned()];
    out.extend(parsed.year.map(|year| format!("year {year}")));
    out.extend(parsed.season.map(|season| format!("S{season}")));
    out.extend(parsed.episodes.map(|value| format!("E{}", span(value))));
    out.extend(parsed.absolute.map(|value| format!("abs {}", span(value))));
    out.extend(parsed.date.map(|date| format!("date {date}")));
    let mut ids = |prefix: &str, ids: &Ids| {
        out.extend(ids.imdb.iter().map(|id| format!("{prefix}imdb {id}")));
        out.extend(ids.tmdb.map(|id| format!("{prefix}tmdb {id}")));
        out.extend(ids.tvdb.map(|id| format!("{prefix}tvdb {id}")));
    };
    ids("", &parsed.ids);
    ids("episode ", &parsed.episode_ids);
    out.join(" | ")
}

fn check(cases: &[(&str, &str)]) {
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(path, expected)| {
            let got = show(parse(path));
            (got != *expected).then(|| format!("{path}\n   want {expected}\n   got  {got}"))
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
}

#[rustfmt::skip]
const DESIGN: &[(&str, &str)] = &[
    ("Good.Omens.S01E03.Hard.Times.1080p.AMZN.WEB-DL.DDP5.1.H.264-NTb.mkv", "episode | Good Omens | S1 | E3"),
    ("Good Omens (2019)/Season 1/Good Omens (2019) - S01E03 - Hard Times.mkv", "episode | Good Omens | year 2019 | S1 | E3"),
    ("Severance/Season 1/03 - In Perpetuity.mkv", "episode | Severance | S1 | E3"),
    ("Severance/S02/Severance.2x07.mkv", "episode | Severance | S2 | E7"),
    ("Fringe 1x02 The Same Old Story.avi", "episode | Fringe | S1 | E2"),
    ("the.wire.s03e11.720p.bluray.x264.mkv", "episode | the wire | S3 | E11"),
    ("Friends.S02E12-E13.The.One.After.the.Superbowl.mkv", "episode | Friends | S2 | E12-13"),
    ("Friends.S10E17E18.mkv", "episode | Friends | S10 | E17-18"),
    ("Stargate SG-1 - 1x01-02 - Children of the Gods.mkv", "episode | Stargate SG-1 | S1 | E1-2"),
    ("Doctor Who (2005)/Specials/Doctor Who (2005) - S00E01.mkv", "episode | Doctor Who | year 2005 | S0 | E1"),
    ("Doctor.Who.2005.S01E01.Rose.mkv", "episode | Doctor Who | year 2005 | S1 | E1"),
    ("Sherlock/Specials/01 - The Abominable Bride.mkv", "episode | Sherlock | S0 | E1"),
    ("[SubsPlease] Sousou no Frieren - 08 (1080p) [ABCD1234].mkv", "episode | Sousou no Frieren | abs 8"),
    ("[Erai-raws] One Piece - 1071v2 [1080p][HEVC].mkv", "episode | One Piece | abs 1071"),
    ("[SubsPlease] Jujutsu Kaisen S2 - 05 (1080p) [0F1E2D3C].mkv", "episode | Jujutsu Kaisen | S2 | E5"),
    ("[Group] Mob Psycho 100 2nd Season - 04 [720p].mkv", "episode | Mob Psycho 100 | S2 | E4"),
    ("[Judas] Spy x Family - S02E03.mkv", "episode | Spy x Family | S2 | E3"),
    ("[Group] Mob Psycho 100 - 07 [BD 1080p].mkv", "episode | Mob Psycho 100 | abs 7"),
    ("[Coalgirls]_Clannad_After_Story_11_(1920x1080_Blu-Ray_FLAC)_[2E4B1F00].mkv", "episode | Clannad After Story | abs 11"),
    ("[Group] Steins;Gate 0 - 01-02 [1080p].mkv", "episode | Steins;Gate 0 | abs 1-2"),
    ("Cowboy Bebop/Season 1/Cowboy Bebop 05.mkv", "episode | Cowboy Bebop | S1 | E5"),
    ("Hajime no Ippo/Hajime no Ippo - Ep 23.mkv", "episode | Hajime no Ippo | abs 23"),
    ("Hellsing Ultimate OVA 04 [BD].mkv", "episode | Hellsing Ultimate | S0 | E4"),
    ("[Group] Kaguya-sama - SP1 [1080p].mkv", "episode | Kaguya-sama | S0 | E1"),
    ("Episode 04.mkv", "unknown | - | abs 4"),
    ("Planet Earth II/Episode 04.mkv", "episode | Planet Earth II | abs 4"),
    ("Crna mačka (2007)/Sezona 2/04.mp4", "episode | Crna mačka | year 2007 | S2 | E4"),
    ("Dark/Staffel 3/Folge 02.mkv", "episode | Dark | S3 | E2"),
    ("The.Daily.Show.2024.03.15.720p.WEB.mkv", "episode | The Daily Show | date 2024-03-15"),
    ("Mr. Robot/Mr. Robot S04E13 Hello Elliot.mkv", "episode | Mr. Robot | S4 | E13"),
    ("Law & Order SVU Season 5 Episode 12.mp4", "episode | Law & Order SVU | S5 | E12"),
    ("24/Season 1/24 - S01E05.mkv", "episode | 24 | S1 | E5"),
    ("1923.S01E02.1080p.WEB.h264.mkv", "episode | 1923 | S1 | E2"),
    ("1899/1899.S01E04.mkv", "episode | 1899 | S1 | E4"),
    ("9-1-1.S07E03.1080p.mkv", "episode | 9-1-1 | S7 | E3"),
    ("The 100/Season 2/The 100 - S02E08.mkv", "episode | The 100 | S2 | E8"),
    ("Battlestar Galactica (2003) {tvdb-73545}/Season 1/01 - 33.mkv", "episode | Battlestar Galactica | year 2003 | S1 | E1 | tvdb 73545"),
    ("The Office (US) [imdbid-tt0386676]/Season 03/The Office S03E01.mkv", "episode | The Office | S3 | E1 | imdb tt0386676"),
    ("Dune.Part.Two.2024.2160p.UHD.BluRay.x265.HDR.DV.TrueHD.7.1.Atmos.mkv", "movie | Dune Part Two | year 2024"),
    ("Blade Runner 2049 (2017).mkv", "movie | Blade Runner 2049 | year 2017"),
    ("Blade.Runner.2049.2017.1080p.BluRay.x264.mkv", "movie | Blade Runner 2049 | year 2017"),
    ("2001 A Space Odyssey (1968) 1080p.mkv", "movie | 2001 A Space Odyssey | year 1968"),
    ("1917.2019.1080p.BluRay.mkv", "movie | 1917 | year 2019"),
    ("2012.mkv", "movie | 2012"),
    ("300.2006.BDRip.avi", "movie | 300 | year 2006"),
    ("Se7en (1995) [tmdbid-807].mkv", "movie | Se7en | year 1995 | tmdb 807"),
    ("tt0111161.mkv", "movie | - | imdb tt0111161"),
    ("The Thing (1982)/movie.mkv", "movie | The Thing | year 1982"),
    ("The Matrix (1999)/tmx-1080p.mkv", "movie | The Matrix | year 1999"),
    ("Spider-Man.Into.the.Spider-Verse.2018.1080p.mkv", "movie | Spider-Man Into the Spider-Verse | year 2018"),
    ("Movies/Alien.Directors.Cut.1979.1080p.mkv", "movie | Alien | year 1979"),
    ("WALL-E.2008.1080p.BluRay.mkv", "movie | WALL-E | year 2008"),
    ("Ocean's Eleven.mkv", "movie | Ocean's Eleven"),
    ("Il Postino [1080p].mp4", "movie | Il Postino"),
    ("VID_20240612_181455.mp4", "unknown | -"),
    ("The Thing (1982)/Extras/Making of.mkv", "skip"),
    ("Dune (2021)/dune-sample.mkv", "skip"),
    ("[Group] Frieren - NCOP1 [BD].mkv", "skip"),
    ("Severance/Season 1/bonus talk.mkv", "unknown | bonus talk"),
    ("Season 1/03 - In Perpetuity.mkv", "unknown | - | S1 | E3"),
    ("DC.Legends.of.Tomorrow.S05E05.mkv", "episode | DC Legends of Tomorrow | S5 | E5"),
    ("Avatar The Last Airbender/Book 1/Avatar - 1x09.mkv", "episode | Avatar | S1 | E9"),
    ("Kill Bill Vol. 2 (2004).mkv", "movie | Kill Bill Vol. 2 | year 2004"),
];

#[rustfmt::skip]
const OWN: &[(&str, &str)] = &[
    // Croatian
    ("Naša mala klinika/1. sezona/Naša mala klinika - 05. epizoda.avi", "episode | Naša mala klinika | S1 | E5"),
    ("Naša mala klinika - 2. sezona 07. epizoda.avi", "episode | Naša mala klinika | S2 | E7"),
    ("Bitange i princeze Sezona 3 Epizoda 11.mp4", "episode | Bitange i princeze | S3 | E11"),
    ("Filmovi/Tko pjeva zlo ne misli (1970).avi", "movie | Tko pjeva zlo ne misli | year 1970"),
    ("Crtići/Ledeno kraljevstvo (2013) sinkronizirano.mkv", "movie | Ledeno kraljevstvo | year 2013"),
    ("Crtići/Kralj lavova (sinkronizirano).mkv", "movie | Kralj lavova"),
    ("Dnevnik 15.03.2024.mp4", "episode | Dnevnik | date 2024-03-15"),
    ("Dnevnik 03.04.2024.mp4", "unknown | Dnevnik 03.04"),
    ("Serije/Počivali u miru/S01/Počivali.u.miru.S01E03.1080p.WEB-DL.mkv", "episode | Počivali u miru | S1 | E3"),
    // German
    ("Dark - Staffel 1 Folge 05 - Wahrheiten.mkv", "episode | Dark | S1 | E5"),
    ("Das.Boot.S02E03.GERMAN.DL.1080p.BluRay.x264-GRP.mkv", "episode | Das Boot | S2 | E3"),
    ("Der.Schuh.des.Manitu.2001.German.DL.1080p.BluRay.x264.mkv", "movie | Der Schuh des Manitu | year 2001"),
    ("Tatort/1. Staffel/Folge 12 (720p).mkv", "episode | Tatort | S1 | E12"),
    ("Lola rennt GERMAN HDTV.avi", "movie | Lola rennt"),
    // French
    ("Lupin/Saison 2/Lupin - 2x03 - Chapitre 8.mkv", "episode | Lupin | S2 | E3"),
    ("Kaamelott 1ère saison Épisode 14.avi", "episode | Kaamelott | S1 | E14"),
    ("Séries/Dix pour cent/Saison 01/E04.mkv", "episode | Dix pour cent | S1 | E4"),
    ("Le.Fabuleux.Destin.d'Amélie.Poulain.2001.TRUEFRENCH.1080p.mkv", "movie | Le Fabuleux Destin d'Amélie Poulain | year 2001"),
    ("Intouchables.VOSTFR.DVDRip.avi", "movie | Intouchables"),
    // Spanish, Italian
    ("La casa de papel/Temporada 3/Capítulo 07.mkv", "episode | La casa de papel | S3 | E7"),
    ("El internado - Temporada 2 Capítulo 4.avi", "episode | El internado | S2 | E4"),
    ("Los Serrano 2ª Temporada - 05.avi", "episode | Los Serrano | S2 | E5"),
    ("Gomorra/Stagione 4/Episodio 11.mkv", "episode | Gomorra | S4 | E11"),
    // Unicode, also decomposed as written by macOS
    ("Crna mačka (2007)/Sezona 2/04.mp4", "episode | Crna mačka | year 2007 | S2 | E4"),
    ("【Group】葬送のフリーレン 第08話 (1080p).mkv", "episode | 葬送のフリーレン | abs 8"),
    ("[Nekomoe][Sousou no Frieren][05][1080P][JPSC].mp4", "episode | Sousou no Frieren | abs 5"),
    ("[Group] Vinland Saga [12v2][1080p].mkv", "episode | Vinland Saga | abs 12"),
    ("Лёд (2018).mkv", "movie | Лёд | year 2018"),
    ("Бригада/1 сезон/05 серия.avi", "episode | Бригада | S1 | E5"),
    ("Frieren – 08.mkv", "episode | Frieren | abs 8"),
    ("Pokémon/Season １/０３.mkv", "episode | Pokémon | S1 | E3"),
    ("[Group] 86 - 05 [1080p].mkv", "episode | 86 | abs 5"),
    // Quality words that are title words
    ("Charlotte's.Web.2006.1080p.BluRay.mkv", "movie | Charlotte's Web | year 2006"),
    ("A.Complete.Unknown.2024.2160p.WEB-DL.mkv", "movie | A Complete Unknown | year 2024"),
    ("The Open House (2018).mkv", "movie | The Open House | year 2018"),
    ("Mr. Holland's Opus (1995).mkv", "movie | Mr. Holland's Opus | year 1995"),
    ("The.Darjeeling.Limited.2007.720p.mkv", "movie | The Darjeeling Limited | year 2007"),
    ("Cam (2018).mkv", "movie | Cam | year 2018"),
    ("Some.Movie.PROPER.1080p.BluRay.mkv", "movie | Some Movie"),
    ("Blade.Runner.The.Directors.Cut.1982.mkv", "movie | Blade Runner The | year 1982"),
    ("Uncut.Gems.2019.mkv", "movie | Uncut Gems | year 2019"),
    // Titles that look like extras
    ("The Menu (2022).mkv", "movie | The Menu | year 2022"),
    ("The Interview.mkv", "movie | The Interview"),
    ("Extras/Season 1/Extras - S01E02.mkv", "episode | Extras | S1 | E2"),
    ("Extras/Making of.mkv", "skip"),
    ("Dune (2021)/Dune-trailer.mkv", "skip"),
    ("Dune (2021)/Dune (2021)-behindthescenes.mkv", "skip"),
    ("[Group] Show - Menu 2 [BD].mkv", "skip"),
    ("[Group] Show - NCED 02v2 [BD].mkv", "skip"),
    ("Severance/Season 1/Sample/sev.s01e01.mkv", "skip"),
    ("notes.txt", "skip"),
    (".hidden.mkv", "skip"),
    ("._Severance.S01E01.mkv", "skip"),
    ("movie.mkv.part", "skip"),
    // Numbers in titles
    ("Blade.Runner.2049.mkv", "movie | Blade Runner 2049"),
    ("Wonder Woman 1984.mkv", "movie | Wonder Woman | year 1984"),
    ("Apollo 13 (1995)/Apollo 13.mkv", "movie | Apollo 13 | year 1995"),
    ("Special 26 (2013)/Special 26.mkv", "movie | Special 26 | year 2013"),
    ("Special.26.2013.1080p.mkv", "movie | Special 26 | year 2013"),
    ("Open Season 3 (2010).mkv", "movie | Open Season 3 | year 2010"),
    ("10x10.mkv", "unknown | - | S10 | E10"),
    ("24/Season 1/24 - 05.mkv", "episode | 24 | S1 | E5"),
    ("9-1-1/Season 2/9-1-1 - 05 - Title.mkv", "episode | 9-1-1 | S2 | E5"),
    ("The 100/Season 2/The 100.mkv", "unknown | The 100"),
    ("2 Broke Girls/Season 1/2 Broke Girls - 05.mkv", "episode | 2 Broke Girls | S1 | E5"),
    ("3 Body Problem/Season 1/3 Body Problem 02 Red Coast.mkv", "episode | 3 Body Problem | S1 | E2"),
    ("M.A.S.H.S01E02.avi", "episode | M.A.S.H | S1 | E2"),
    ("Marvels.Agents.of.S.H.I.E.L.D.S02E01.720p.mkv", "episode | Marvels Agents of S.H.I.E.L.D | S2 | E1"),
    ("[REC] (2007).mkv", "movie | REC | year 2007"),
    ("01 - Iron Man (2008).mkv", "movie | Iron Man | year 2008"),
    ("2 Broke Girls/Season 1/2 Broke Girls Pilot.mkv", "unknown | 2 Broke Girls Pilot"),
    ("Toy Story/Toy Story 3.mkv", "movie | Toy Story 3"),
    ("Cowboy Bebop/Cowboy Bebop 05.mkv", "episode | Cowboy Bebop | abs 5"),
    ("The Matrix/The Matrix 2 Reloaded.mkv", "movie | The Matrix 2 Reloaded"),
    ("Star.Wars.Episode.4.A.New.Hope.1977.1080p.mkv", "episode | Star Wars | abs 4"),
    ("Ocean's 8 (2018)/oceans-8.mkv", "movie | Ocean's 8 | year 2018"),
    ("It (2017)/It.mkv", "movie | It | year 2017"),
    ("X.mkv", "movie | X"),
    ("7 (Seven) (1995).mkv", "movie | 7 (Seven) | year 1995"),
    ("1984.1984.720p.mkv", "movie | 1984 | year 1984"),
    ("Movie.Name.2019.DVDRip.CD2.avi", "movie | Movie Name | year 2019"),
    ("Show (2019-2022)/Season 2/Show S02E01.mkv", "episode | Show | year 2019 | S2 | E1"),
    ("Harry Potter Collection/8 - Deathly Hallows Part 2 (2011).mkv", "movie | Deathly Hallows Part 2 | year 2011"),
    ("3.10 to Yuma (2007).mkv", "movie | 3.10 to Yuma | year 2007"),
    ("50-50 (2011).mkv", "movie | 50-50 | year 2011"),
    ("Star Trek TNG/Season 1/Star Trek TNG 1-05.mkv", "unknown | Star Trek TNG 1-05"),
    ("Naruto Shippuden/Naruto Shippuden - 001-002 - Homecoming.mkv", "episode | Naruto Shippuden | abs 1-2"),
    ("El Ministerio del Tiempo - T02E05.mkv", "episode | El Ministerio del Tiempo | S2 | E5"),
    ("Игра престолов 3 сезон 9 серия.mkv", "episode | Игра престолов | S3 | E9"),
    ("[ www.site.com ] - Ted.Lasso.S03E01.mkv", "episode | Ted Lasso | S3 | E1"),
    ("movie (1).mp4", "unknown | -"),
    ("Tom Clancy's Jack Ryan/S03/E01.mkv", "episode | Tom Clancy's Jack Ryan | S3 | E1"),
    ("Mission.Impossible.-.Dead.Reckoning.Part.One.2023.1080p.mkv", "movie | Mission Impossible - Dead Reckoning Part One | year 2023"),
    ("90210.S01E01.mkv", "episode | 90210 | S1 | E1"),
    // Folders
    ("Severance.S01.1080p.BluRay-GRP/03 - In Perpetuity.mkv", "episode | Severance | S1 | E3"),
    ("Severance.S01-S02.1080p/Severance.S02E01.mkv", "episode | Severance | S2 | E1"),
    ("Severance.S01E05.1080p.WEB-GRP/a8f3c1b2d4e5f6a7b8c9.mkv", "episode | Severance | S1 | E5"),
    ("Severance/Season 1/Severance.S01E05-GRP/severance.s01e05.mkv", "episode | Severance | S1 | E5"),
    ("Movies/2019/Parasite.mkv", "movie | Parasite"),
    ("Movies/The Matrix (1999)/title_t00.mkv", "movie | The Matrix | year 1999"),
    ("Movies/film.mkv", "unknown | -"),
    ("Halloween Collection (1978-2022)/Halloween Kills.mkv", "movie | Halloween Kills"),
    ("Marvel Collection {tmdb-86311}/Iron Man (2008).mkv", "movie | Iron Man | year 2008"),
    ("Avatar The Last Airbender/Season 1/Avatar - 1x09.mkv", "episode | Avatar | S1 | E9"),
    ("Mythbusters/Season 2005/Mythbusters - S2005E03.mkv", "episode | Mythbusters | S2005 | E3"),
    ("Show/Season 1-3/Show 05.mkv", "episode | Show | abs 5"),
    ("Show S02/Show - 05.mkv", "episode | Show | S2 | E5"),
    ("Show.S01.COMPLETE.1080p.mkv", "unknown | Show | S1"),
    ("Kill Bill CD1.avi", "movie | Kill Bill"),
    // Ids
    ("The Office [imdbid-tt0386676] S03E01.mkv", "episode | The Office | S3 | E1 | imdb tt0386676"),
    ("The Office S03E01 [tt1025814].mkv", "episode | The Office | S3 | E1 | episode imdb tt1025814"),
    ("Heat (1995) {tmdb=949}{imdb-tt0113277}.mkv", "movie | Heat | year 1995 | imdb tt0113277 | tmdb 949"),
    ("Dune {tmdb-99999999999}.mkv", "movie | Dune"),
    // Marks
    ("[Group] Show - 12.5 [1080p].mkv", "unknown | Show - 12.5"),
    ("Friends.S01E01-S01E03.mkv", "episode | Friends | S1 | E1-3"),
    ("Show.S01E05-1080p.mkv", "episode | Show | S1 | E5"),
    ("Show.S01E05-10bit.mkv", "episode | Show | S1 | E5"),
    ("Show.S01EP05.mkv", "episode | Show | S1 | E5"),
    ("Show S01 Folge 02.mkv", "episode | Show | S1 | E2"),
    ("Monogatari Series - 05.mkv", "episode | Monogatari Series | abs 5"),
    ("[Group] Attack on Titan S3 Part 2 - 05.mkv", "episode | Attack on Titan S3 Part 2 | abs 5"),
    ("Show.2024-13-45.mkv", "movie | Show | year 2024"),
    ("www.site.org - Severance S01E02.mkv", "episode | Severance | S1 | E2"),
    ("[Group] Show (Dub) - 05.mkv", "episode | Show | abs 5"),
    // Cameras
    ("20240612_181455.mp4", "unknown | -"),
    ("2024-01-01 12-00-00.mkv", "unknown | -"),
    ("Screen Recording 2024-01-01 at 10.00.00.mov", "unknown | -"),
    ("Signal 1995.mkv", "movie | Signal | year 1995"),
    // Only digits
    ("04.mkv", "unknown | -"),
    ("00012.m2ts", "unknown | -"),
    ("Planet Earth II/04.mkv", "episode | Planet Earth II | abs 4"),
    ("99999999999999999999.mkv", "unknown | -"),
    ("Show S99999E99999.mkv", "movie | Show S99999E99999"),
    ("300.mkv", "movie | 300"),
];

#[test]
fn names_from_the_design() {
    assert_eq!(DESIGN.len(), 63);
    check(DESIGN);
}

#[test]
fn own_names() {
    check(OWN);
}

#[test]
fn folder_name_is_kept_when_it_differs() {
    let parsed = parse("The Office (US) (2005)/Season 3/Office - 3x01.mkv").unwrap();
    assert_eq!(parsed.title, "Office");
    assert_eq!(parsed.folder_title.as_deref(), Some("The Office (US)"));
    assert_eq!(parsed.folder_year, Some(2005));
    // Without season folders the folder is no proof.
    let parsed = parse("Stuff/Office - 3x01.mkv").unwrap();
    assert_eq!(parsed.folder_title, None);
}

#[test]
fn years_without_brackets_are_marked() {
    assert!(parse("Wonder Woman 1984.mkv").unwrap().loose_year);
    assert!(!parse("Dune (2021).mkv").unwrap().loose_year);
    assert!(!parse("Dune.mkv").unwrap().loose_year);
}

/// The same vectors as `providers::matching`, so that both compare alike.
#[test]
fn keys_ignore_case_and_signs() {
    assert_eq!(title_key("Spider-Man: No Way Home"), "spidermannowayhome");
    assert_eq!(title_key("Law & Order"), "laworder");
    assert_eq!(title_key("Crna mac\u{30c}ka"), title_key("CRNA MAČKA"));
    assert_eq!(title_key("葬送のフリーレン"), "葬送のフリーレン");
    assert_eq!(title_key(" - !"), "");
    assert_ne!(title_key("Attack on Titan"), title_key("Attack on Titans"));
}

#[test]
fn show_folders() {
    for (rel, kind, expected) in [
        ("Show/Season 1/a.mkv", Kind::Episode, "Show"),
        (
            "TV/Show/Season 1/Show.S01E01-G/a.mkv",
            Kind::Episode,
            "TV/Show",
        ),
        ("Show/a.mkv", Kind::Episode, "Show"),
        ("Season 1/a.mkv", Kind::Unknown, ""),
        ("Downloads/a.mkv", Kind::Episode, "Downloads"),
        ("a.mkv", Kind::Episode, ""),
        (
            "Movies/Dune (2021)/a.mkv",
            Kind::Movie,
            "Movies/Dune (2021)",
        ),
        (
            "Crna mac\u{30c}ka/S1/a.mkv",
            Kind::Episode,
            "Crna mac\u{30c}ka",
        ),
    ] {
        assert_eq!(show_dir(rel, kind), expected, "{rel}");
    }
}

#[test]
fn skipped_folders() {
    assert!(skip_dir(&[], "@eaDir"));
    assert!(skip_dir(&["Show"], ".hidden"));
    assert!(skip_dir(&["Dune (2021)"], "Extras"));
    assert!(skip_dir(&["Movies", "Dune"], "featurettes"));
    assert!(!skip_dir(&[], "Extras"));
    assert!(!skip_dir(&["TV Shows"], "Extras"));
    assert!(!skip_dir(&[], "Season 1"));
}

/// Small xorshift: repeatable, and no crate for it.
struct Random(u64);

impl Random {
    fn below(&mut self, end: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % end as u64) as usize
    }
}

fn check_sane(path: &str) {
    if let Some(parsed) = parse(path) {
        for span in [parsed.episodes, parsed.absolute].into_iter().flatten() {
            assert!(
                span.first <= span.last && span.last - span.first <= 20,
                "{path:?}"
            );
        }
        assert!(parsed.title.chars().count() <= 900, "{path:?}");
        assert!(
            parsed.year.is_none_or(|year| (1900..2040).contains(&year)),
            "{path:?}"
        );
        assert!(rel_prefix(path, show_dir(path, parsed.kind)), "{path:?}");
        assert_eq!(parse(path), Some(parsed), "{path:?}");
    }
}

fn rel_prefix(path: &str, dir: &str) -> bool {
    dir.is_empty()
        || path
            .strip_prefix(dir)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[test]
fn random_names_do_not_panic() {
    const PIECES: &[&str] = &[
        "S",
        "s0",
        "E",
        "e1",
        "1",
        "02",
        "x",
        "x05",
        "-",
        " - ",
        ".",
        "_",
        " ",
        "[",
        "]",
        "(",
        ")",
        "{",
        "}",
        "/",
        "Season",
        "Sezona ",
        "Épisode",
        "Folge",
        "第",
        "話",
        "1080p",
        "WEB",
        "2024",
        "19",
        "tt",
        "tt1234567",
        "tmdb-",
        "imdbid-",
        "č",
        "c\u{30c}",
        "ß",
        "İ",
        "ﬁ",
        "😀",
        "\u{202e}",
        "\0",
        "\n",
        "www.",
        "Extras",
        "Specials",
        "NCOP",
        "menu",
        "sample",
        "v2",
        "99999999999",
        "H.264",
        "1920x1080",
        "(2003-",
        "'",
        "\\",
        "Cut",
        "Directors",
        "OVA",
    ];
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for _ in 0..15_000 {
        let mut path = String::new();
        for _ in 0..random.below(14) {
            path.push_str(PIECES[random.below(PIECES.len())]);
        }
        path.push_str(".mkv");
        check_sane(&path);
    }
    // Any characters at all.
    for _ in 0..8_000 {
        let mut path: String = (0..random.below(24))
            .filter_map(|_| char::from_u32(random.below(0x3100) as u32))
            .collect();
        path.push_str(".mp4");
        check_sane(&path);
    }
    // Every design name cut and joined at random places.
    for _ in 0..8_000 {
        let mut path: String = String::new();
        for _ in 0..2 {
            let name = DESIGN[random.below(DESIGN.len())].0;
            let cut = random.below(name.chars().count());
            path.extend(name.chars().skip(cut));
        }
        check_sane(&path);
    }
}

#[test]
fn hostile_names_are_fast() {
    let start = std::time::Instant::now();
    for piece in [
        ".",
        "[",
        "(",
        "S1",
        "1-",
        "- 1 ",
        "s01e01",
        "tt1234567",
        "(2003",
        "č",
        "E1-",
        "season 1 ",
        "[]",
        "{}",
        "...a",
        "x264 ",
        "1920x1080",
        "WEB.",
        "Cut ",
        "/",
        "S01/",
        "第1",
        "a.b.",
    ] {
        check_sane(&format!("{}.mkv", piece.repeat(20_000)));
        check_sane(&format!("Show/{} - 05.mkv", piece.repeat(60)));
    }
    assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
}

#[test]
fn stored_names_stay_readable() {
    let parsed = parse("Dark/Staffel 3/Folge 02.mkv").unwrap();
    let text = serde_json::to_string(&parsed).unwrap();
    assert_eq!(serde_json::from_str::<Parsed>(&text).unwrap(), parsed);
}
