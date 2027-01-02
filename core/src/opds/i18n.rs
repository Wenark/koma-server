use std::collections::HashMap;
use std::fmt::{self, Write as _};

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::opds::locale::{self, Locale};

const BUNDLES: [(&str, &str); 17] = [
    ("", include_str!("i18n_data/base.xml")),
    ("ar", include_str!("i18n_data/ar.xml")),
    ("ca", include_str!("i18n_data/ca.xml")),
    ("de", include_str!("i18n_data/de.xml")),
    ("el", include_str!("i18n_data/el.xml")),
    ("es", include_str!("i18n_data/es.xml")),
    ("fr", include_str!("i18n_data/fr.xml")),
    ("he", include_str!("i18n_data/he.xml")),
    ("it", include_str!("i18n_data/it.xml")),
    ("ja", include_str!("i18n_data/ja.xml")),
    ("ko", include_str!("i18n_data/ko.xml")),
    ("pl", include_str!("i18n_data/pl.xml")),
    ("pt", include_str!("i18n_data/pt.xml")),
    ("ru", include_str!("i18n_data/ru.xml")),
    ("ta", include_str!("i18n_data/ta.xml")),
    ("vi", include_str!("i18n_data/vi.xml")),
    ("zh_CN", include_str!("i18n_data/zh_CN.xml")),
];

const LANGUAGES: &str = include_str!("i18n_data/languages.json");

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum I18nError {
    InvalidLanguageRange(String),
    MissingResource(String),
    Format(String),
    Resource(String),
}

impl fmt::Display for I18nError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLanguageRange(message)
            | Self::MissingResource(message)
            | Self::Format(message)
            | Self::Resource(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for I18nError {}

#[derive(Clone, Copy, Debug)]
pub enum FormatArg<'a> {
    Str(&'a str),
    Int(i32),
    Long(i64),
}

pub struct Bundle {
    entries: HashMap<String, String>,
}

impl Bundle {
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.entries.get(key).map(String::as_str)
    }

    pub fn localized(&self, key: &str) -> Result<String, I18nError> {
        self.get(key)
            .map(str::to_owned)
            .ok_or_else(|| I18nError::MissingResource(key.to_owned()))
    }

    pub fn localized_args(
        &self,
        key: &str,
        arguments: &[FormatArg<'_>],
    ) -> Result<String, I18nError> {
        let template = self
            .get(key)
            .ok_or_else(|| I18nError::MissingResource(key.to_owned()))?;
        format_message(template, arguments)
    }
}

pub struct Localization {
    supported: Vec<Locale>,
    supported_tags: Vec<String>,
    base: Bundle,
    lang_bundles: HashMap<&'static str, Bundle>,
    region_bundles: Vec<(&'static str, &'static str, Bundle)>,
}

fn string_name(element: &quick_xml::events::BytesStart<'_>) -> Result<Option<String>, I18nError> {
    if element.local_name().as_ref() != "string" {
        return Ok(None);
    }
    let mut name = None;
    for attribute in element.attributes() {
        let attribute = attribute.map_err(|error| I18nError::Resource(error.to_string()))?;
        if attribute.key.as_ref() == "name" {
            name = Some(
                quick_xml::escape::unescape(&attribute.value)
                    .map_err(|error| I18nError::Resource(error.to_string()))?
                    .into_owned(),
            );
        }
    }
    Ok(name)
}

fn parse_strings(xml: &str) -> Result<HashMap<String, String>, I18nError> {
    let mut reader = Reader::from_str(xml);
    let mut entries = HashMap::new();
    let mut current: Option<(String, String)> = None;
    loop {
        let event = reader
            .read_event()
            .map_err(|error| I18nError::Resource(error.to_string()))?;
        match event {
            Event::Start(element) => {
                if let Some(name) = string_name(&element)? {
                    current = Some((name, String::new()));
                }
            }
            Event::Empty(element) => {
                if let Some(name) = string_name(&element)? {
                    entries.insert(name, String::new());
                }
            }
            Event::Text(text) => {
                if let Some((_, value)) = current.as_mut() {
                    let decoded = quick_xml::escape::unescape(&text)
                        .map_err(|error| I18nError::Resource(error.to_string()))?;
                    value.push_str(&decoded);
                }
            }
            Event::GeneralRef(reference) => {
                if let Some((_, value)) = current.as_mut() {
                    let raw = format!("&{};", reference.as_ref());
                    let decoded = quick_xml::escape::unescape(&raw)
                        .map_err(|error| I18nError::Resource(error.to_string()))?;
                    value.push_str(&decoded);
                }
            }
            Event::End(element) => {
                if element.local_name().as_ref() == "string"
                    && let Some((name, value)) = current.take()
                {
                    let value = value.trim_start_matches([' ', '\t', '\u{c}', '\r', '\n']);
                    entries.insert(name, value.replace("\\'", "'"));
                }
            }
            Event::Eof => break,
            Event::CData(_)
            | Event::Comment(_)
            | Event::Decl(_)
            | Event::PI(_)
            | Event::DocType(_) => {}
        }
    }
    Ok(entries)
}

fn parse_languages(json: &str) -> Result<Vec<Locale>, I18nError> {
    let value: serde_json::Value =
        serde_json::from_str(json).map_err(|error| I18nError::Resource(error.to_string()))?;
    let langs = value
        .get("langs")
        .and_then(serde_json::Value::as_array)
        .ok_or_else(|| I18nError::Resource(String::from("languages.json has no langs")))?;
    Ok(langs
        .iter()
        .filter_map(serde_json::Value::as_str)
        .map(Locale::for_language_tag)
        .collect())
}

fn write_format_arg(
    out: &mut String,
    conversion: char,
    argument: FormatArg<'_>,
) -> Result<(), I18nError> {
    match (conversion, argument) {
        ('s', FormatArg::Str(value)) => out.push_str(value),
        ('s' | 'd', FormatArg::Int(value)) => {
            assert!(write!(out, "{value}").is_ok());
        }
        ('s' | 'd', FormatArg::Long(value)) => {
            assert!(write!(out, "{value}").is_ok());
        }
        (_, argument) => {
            return Err(I18nError::Format(format!(
                "conversion {conversion} is not compatible with {}",
                match argument {
                    FormatArg::Str(_) => "String",
                    FormatArg::Int(_) => "Integer",
                    FormatArg::Long(_) => "Long",
                }
            )));
        }
    }
    Ok(())
}

fn format_message(template: &str, arguments: &[FormatArg<'_>]) -> Result<String, I18nError> {
    let bytes = template.as_bytes();
    let mut out = String::with_capacity(template.len());
    let mut index = 0;
    let mut next_argument = 0;
    while index < bytes.len() {
        let Some(rel_pct) = bytes.iter().skip(index).position(|&b| b == b'%') else {
            out.push_str(&template[index..]);
            break;
        };
        out.push_str(&template[index..index + rel_pct]);
        index += rel_pct + 1;
        let start = index;
        while bytes.get(index).is_some_and(u8::is_ascii_digit) {
            index += 1;
        }
        let explicit_position = if index > start && bytes.get(index) == Some(&b'$') {
            let digits = &template[start..index];
            index += 1;
            Some(
                digits
                    .parse::<usize>()
                    .map_err(|error| {
                        I18nError::Format(format!("bad argument index {digits}: {error}"))
                    })?
                    .checked_sub(1)
                    .ok_or_else(|| I18nError::Format(String::from("argument index 0")))?,
            )
        } else {
            index = start;
            None
        };
        while index < bytes.len()
            && matches!(
                bytes.get(index),
                Some(b'-' | b'+' | b' ' | b'0'..=b'9' | b',' | b'(' | b'#' | b'.')
            )
        {
            index += 1;
        }
        let conversion = template[index..]
            .chars()
            .next()
            .ok_or_else(|| I18nError::Format(String::from("truncated format")))?;
        index += conversion.len_utf8();
        if conversion == '%' {
            out.push('%');
            continue;
        }
        let position = explicit_position.unwrap_or_else(|| {
            let position = next_argument;
            next_argument += 1;
            position
        });
        let argument = *arguments
            .get(position)
            .ok_or_else(|| I18nError::Format(format!("missing argument {}", position + 1)))?;
        write_format_arg(&mut out, conversion, argument)?;
    }
    Ok(out)
}

impl Localization {
    pub fn initialize() -> Result<Self, I18nError> {
        let supported = parse_languages(LANGUAGES)?;
        let supported_tags = supported
            .iter()
            .map(|locale| locale.language_tag().to_ascii_lowercase())
            .collect();
        let mut base_entries = HashMap::new();
        let mut raw_lang: Vec<(&'static str, HashMap<String, String>)> = Vec::new();
        let mut raw_region: Vec<(&'static str, &'static str, HashMap<String, String>)> = Vec::new();
        for (name, xml) in BUNDLES {
            let parsed = parse_strings(xml)?;
            if name.is_empty() {
                base_entries = parsed;
            } else if let Some((lang, region)) = name.split_once('_') {
                raw_region.push((lang, region, parsed));
            } else {
                raw_lang.push((name, parsed));
            }
        }
        let mut lang_bundles = HashMap::with_capacity(raw_lang.len());
        for (lang, parsed) in raw_lang {
            let mut merged = base_entries.clone();
            merged.extend(parsed);
            lang_bundles.insert(lang, Bundle { entries: merged });
        }
        let mut region_bundles = Vec::with_capacity(raw_region.len());
        for (lang, region, parsed) in raw_region {
            let mut merged = lang_bundles
                .get(lang)
                .map_or_else(|| base_entries.clone(), |bundle| bundle.entries.clone());
            merged.extend(parsed);
            region_bundles.push((lang, region, Bundle { entries: merged }));
        }
        Ok(Self {
            supported,
            supported_tags,
            base: Bundle {
                entries: base_entries,
            },
            lang_bundles,
            region_bundles,
        })
    }

    #[must_use]
    pub fn supported(&self) -> &[Locale] {
        &self.supported
    }

    #[must_use]
    pub fn bundle(&self, locale: &Locale) -> &Bundle {
        let language = locale.language();
        if language.is_empty() {
            return &self.base;
        }
        let region = locale.region();
        if !region.is_empty()
            && let Some((_, _, bundle)) = self
                .region_bundles
                .iter()
                .find(|(lang, reg, _)| *lang == language && *reg == region)
        {
            return bundle;
        }
        self.lang_bundles.get(language).unwrap_or(&self.base)
    }

    pub fn ctx_to_locale(
        &self,
        lang_param: Option<&str>,
        accept_language: Option<&str>,
    ) -> Result<Locale, I18nError> {
        let default = Locale::system_default();
        self.ctx_to_locale_with_default(lang_param, accept_language, &default)
    }

    pub fn ctx_to_locale_with_default(
        &self,
        lang_param: Option<&str>,
        accept_language: Option<&str>,
        default: &Locale,
    ) -> Result<Locale, I18nError> {
        locale::resolve_with_tags(
            lang_param,
            accept_language,
            &self.supported,
            &self.supported_tags,
            default,
        )
    }

    pub fn localized(&self, key: &str, locale: &Locale) -> Result<String, I18nError> {
        self.bundle(locale).localized(key)
    }

    pub fn localized_args(
        &self,
        key: &str,
        locale: &Locale,
        arguments: &[FormatArg<'_>],
    ) -> Result<String, I18nError> {
        self.bundle(locale).localized_args(key, arguments)
    }
}

#[cfg(test)]
mod tests {
    use super::format_message;
    use super::{FormatArg, Localization};
    use crate::opds::fixtures::{rows, unhex};
    use crate::opds::locale::Locale;

    fn localization() -> Localization {
        Localization::initialize().unwrap()
    }

    #[test]
    fn every_resource_value_matches_the_original() {
        let data = include_str!("../../tests/fixtures/opds/strings.tsv");
        let localization = localization();
        for row in rows(data) {
            let locale = Locale::for_language_tag(row.first().unwrap());
            assert_eq!(
                localization
                    .localized(row.get(1).unwrap(), &locale)
                    .unwrap(),
                unhex(row.get(2).unwrap()).replace("Suwayomi", "Koma"),
                "locale {} key {}",
                *row.first().unwrap(),
                *row.get(1).unwrap()
            );
        }
    }

    #[test]
    fn formatted_resources_match_the_original() {
        let data = include_str!("../../tests/fixtures/opds/format.tsv");
        let localization = localization();
        for row in rows(data) {
            let locale = Locale::for_language_tag(row.first().unwrap());
            let mut strings: Vec<String> = Vec::new();
            let mut numbers: Vec<i64> = Vec::new();
            let mut arguments: Vec<FormatArg<'_>> = Vec::new();
            for part in row.get(2).unwrap().split('|') {
                match part.strip_prefix("i:") {
                    Some(value) => numbers.push(value.parse().unwrap()),
                    None => strings.push(unhex(part.strip_prefix("s:").unwrap())),
                }
            }
            let (mut string_index, mut number_index) = (0, 0);
            for part in row.get(2).unwrap().split('|') {
                if part.starts_with("i:") {
                    let value = *numbers.get(number_index).unwrap();
                    arguments.push(FormatArg::Long(value));
                    number_index += 1;
                } else {
                    arguments.push(FormatArg::Str(strings.get(string_index).unwrap()));
                    string_index += 1;
                }
            }
            assert_eq!(
                localization
                    .localized_args(row.get(1).unwrap(), &locale, &arguments)
                    .unwrap(),
                unhex(row.get(3).unwrap()),
                "locale {} key {}",
                *row.first().unwrap(),
                *row.get(1).unwrap()
            );
        }
    }

    #[test]
    fn direct_resource_lookup_matches_the_original() {
        let data = include_str!("../../tests/fixtures/opds/resource-direct.tsv");
        let localization = localization();
        for row in rows(data) {
            let locale = Locale::for_language_tag(&unhex(row.first().unwrap()));
            assert_eq!(
                localization.localized("opds_feeds_root", &locale).unwrap(),
                unhex(row.get(1).unwrap()).replace("Suwayomi", "Koma"),
                "locale {}",
                unhex(row.first().unwrap())
            );
            assert_eq!(
                localization
                    .localized_args("opds_error_manga_not_found", &locale, &[FormatArg::Int(7)])
                    .unwrap(),
                unhex(row.get(2).unwrap()),
                "locale {}",
                unhex(row.first().unwrap())
            );
        }
    }

    #[test]
    fn locale_resolution_matches_the_original() {
        let data = include_str!("../../tests/fixtures/opds/resolve.tsv");
        let localization = localization();
        let default = Locale::for_language_tag("en");
        for row in rows(data) {
            let lang = if *row.first().unwrap() == "-" {
                None
            } else {
                Some(unhex(row.first().unwrap()))
            };
            let header = if *row.get(1).unwrap() == "-" {
                None
            } else {
                Some(unhex(row.get(1).unwrap()))
            };
            let expected = unhex(row.get(2).unwrap());
            let result = localization.ctx_to_locale_with_default(
                lang.as_deref(),
                header.as_deref(),
                &default,
            );
            if let Some(expected) = expected.strip_prefix("OK:") {
                assert_eq!(
                    result.unwrap().language_tag(),
                    expected,
                    "lang {lang:?} header {header:?}"
                );
            } else {
                assert!(
                    result.is_err(),
                    "lang {lang:?} header {header:?} should fail with {expected}"
                );
            }
        }
    }

    #[test]
    fn accept_language_ranges_resolve_like_the_original() {
        let data = include_str!("../../tests/fixtures/opds/ranges.tsv");
        let localization = localization();
        for row in rows(data) {
            let header = unhex(row.first().unwrap());
            let expected = unhex(row.get(2).unwrap());
            let result = crate::opds::locale::lookup(localization.supported(), &header);
            if expected.starts_with("ERR:") {
                assert!(result.is_err(), "header {header:?}");
            } else if expected == "NULL" {
                assert_eq!(result.unwrap(), None, "header {header:?}");
            } else {
                assert_eq!(
                    result.unwrap().unwrap().language_tag(),
                    expected,
                    "header {header:?}"
                );
            }
        }
    }

    #[test]
    fn format_message_handles_positional_arguments() {
        assert_eq!(
            format_message("%2$s and %1$s", &[FormatArg::Str("a"), FormatArg::Str("b")]).unwrap(),
            "b and a"
        );
        assert_eq!(
            format_message("%1$d of %2$d", &[FormatArg::Int(2), FormatArg::Int(3)]).unwrap(),
            "2 of 3"
        );
        assert_eq!(format_message("100%%", &[]).unwrap(), "100%");
        assert!(format_message("%1$d", &[FormatArg::Str("x")]).is_err());
        assert!(format_message("%1$s", &[]).is_err());
    }

    #[test]
    fn missing_resource_is_an_error() {
        let localization = localization();
        let locale = Locale::for_language_tag("en");
        assert!(localization.localized("no_such_key", &locale).is_err());
    }
}
