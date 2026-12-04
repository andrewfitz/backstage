use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{Namespace, ResolveResult};
use quick_xml::{NsReader, XmlVersion};
use url::Url;

use crate::{Architecture, Result};

pub const MAX_BYTES: u64 = 256 * 1024;
const SPARKLE: Namespace<'static> =
    Namespace(b"http://www.andymatuschak.org/xml-namespaces/sparkle");

#[derive(Clone, Copy, PartialEq, Eq)]
enum Element {
    Rss,
    Channel,
    Item,
    Version,
    Other,
}

#[derive(Default)]
struct Item {
    version: Option<String>,
    native_enclosure: Option<Enclosure>,
    duplicate_native_enclosure: bool,
}

#[derive(Default)]
struct Enclosure {
    platform: Option<String>,
    length: Option<String>,
    signature: Option<String>,
    url: Option<String>,
}

pub fn check(
    xml: &[u8],
    version: &str,
    architecture: Architecture,
    size: u64,
    signature: &str,
    fixture_filename: Option<&str>,
) -> Result<()> {
    let platform = match architecture {
        Architecture::X64 => "windows-x64",
        Architecture::Arm64 => "windows-arm64",
    };
    let mut reader = NsReader::from_reader(std::str::from_utf8(xml)?.as_bytes());
    reader.config_mut().expand_empty_elements = true;
    let mut elements = Vec::new();
    let mut item = Item::default();
    let mut saw_rss = false;
    let mut saw_channel = false;
    let mut found = false;

    loop {
        match reader.read_event()? {
            Event::Start(start) => {
                let (namespace, name) = reader.resolver().resolve_element(start.name());
                let element = match (elements.as_slice(), namespace, name.as_ref()) {
                    ([], ResolveResult::Unbound, b"rss") if !saw_rss => {
                        saw_rss = true;
                        Element::Rss
                    }
                    ([Element::Rss], ResolveResult::Unbound, b"channel") => {
                        if saw_channel {
                            return Err("appcast must have one RSS channel".into());
                        }
                        saw_channel = true;
                        Element::Channel
                    }
                    ([Element::Rss, Element::Channel], ResolveResult::Unbound, b"item") => {
                        item = Item::default();
                        Element::Item
                    }
                    (
                        [Element::Rss, Element::Channel, Element::Item],
                        ResolveResult::Bound(SPARKLE),
                        b"version",
                    ) => {
                        if item.version.replace(String::new()).is_some() {
                            return Err("appcast item contains duplicate version elements".into());
                        }
                        Element::Version
                    }
                    (
                        [Element::Rss, Element::Channel, Element::Item],
                        ResolveResult::Unbound,
                        b"enclosure",
                    ) => {
                        let enclosure = read_enclosure(&reader, &start)?;
                        if enclosure.platform.as_deref() == Some(platform)
                            && item.native_enclosure.replace(enclosure).is_some()
                        {
                            item.duplicate_native_enclosure = true;
                        }
                        Element::Other
                    }
                    ([], _, _) => return Err("appcast must have one RSS root".into()),
                    ([.., Element::Version], _, _) => {
                        return Err("nested appcast version element".into());
                    }
                    _ => Element::Other,
                };
                elements.push(element);
            }
            Event::Text(text) if elements.last() == Some(&Element::Version) => {
                item.version
                    .as_mut()
                    .expect("opened version element")
                    .push_str(&text.decode()?);
            }
            Event::End(_) => {
                if elements.pop() == Some(Element::Item)
                    && item.version.as_deref().map(str::trim) == Some(version)
                    && let Some(enclosure) = item.native_enclosure.take()
                {
                    if found || item.duplicate_native_enclosure {
                        return Err(
                            "appcast has duplicate enclosures for this version and architecture"
                                .into(),
                        );
                    }
                    if enclosure
                        .length
                        .as_deref()
                        .and_then(|length| length.parse().ok())
                        != Some(size)
                        || enclosure.signature.as_deref() != Some(signature)
                    {
                        return Err(
                            "appcast enclosure size or signature differs from the signed manifest"
                                .into(),
                        );
                    }
                    let url = enclosure
                        .url
                        .as_deref()
                        .ok_or("appcast enclosure URL is missing")?;
                    if Some(url) != fixture_filename && !is_https_url(url) {
                        return Err(
                            "appcast enclosure URL must be HTTPS or the fixture filename".into(),
                        );
                    }
                    found = true;
                }
            }
            Event::CData(_) | Event::GeneralRef(_)
                if elements.last() == Some(&Element::Version) =>
            {
                return Err("appcast version must use plain text".into());
            }
            Event::Text(text) if elements.is_empty() && !text.decode()?.trim().is_empty() => {
                return Err("appcast has text outside its RSS root".into());
            }
            Event::CData(_) | Event::GeneralRef(_) if elements.is_empty() => {
                return Err("appcast has content outside its RSS root".into());
            }
            Event::DocType(_) => return Err("appcast document types are unsupported".into()),
            Event::Eof => break,
            _ => {}
        }
    }
    if !elements.is_empty() {
        return Err("appcast has unclosed elements".into());
    }
    if !saw_channel {
        return Err("appcast must have one RSS channel".into());
    }
    if !found {
        return Err("appcast has no enclosure for the signed version and architecture".into());
    }
    Ok(())
}

fn read_enclosure(reader: &NsReader<&[u8]>, element: &BytesStart<'_>) -> Result<Enclosure> {
    let mut enclosure = Enclosure::default();
    for attribute in element.attributes() {
        let attribute = attribute?;
        let (namespace, name) = reader.resolver().resolve_attribute(attribute.key);
        let slot = match (namespace, name.as_ref()) {
            (ResolveResult::Bound(SPARKLE), b"os") => &mut enclosure.platform,
            (ResolveResult::Bound(SPARKLE), b"edSignature") => &mut enclosure.signature,
            (ResolveResult::Unbound, b"length") => &mut enclosure.length,
            (ResolveResult::Unbound, b"url") => &mut enclosure.url,
            _ => continue,
        };
        if slot
            .replace(
                attribute
                    .decoded_and_normalized_value(XmlVersion::Explicit1_0, reader.decoder())?
                    .into_owned(),
            )
            .is_some()
        {
            return Err("appcast enclosure has duplicate attributes".into());
        }
    }
    Ok(enclosure)
}

fn is_https_url(value: &str) -> bool {
    let Some(authority_and_path) = value.strip_prefix("https://") else {
        return false;
    };
    let authority = authority_and_path
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    if authority.is_empty()
        || authority.contains('@')
        || value.contains(['\\', '#'])
        || value
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
        || value.as_bytes().iter().enumerate().any(|(index, &byte)| {
            byte == b'%'
                && !value
                    .as_bytes()
                    .get(index + 1..index + 3)
                    .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
        })
    {
        return false;
    }
    Url::parse(value).is_ok_and(|url| url.has_host())
}
