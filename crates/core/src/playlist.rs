//! Playlist extraction and batch-file input.
//!
//! Playlists are extracted in **flat mode**: each entry comes straight from the
//! InnerTube `browse` response, so listing a playlist with hundreds of videos
//! costs one request per page and never resolves the individual videos. Call
//! `extract` on an entry URL when the full format list is needed.
//!
//! Pagination is defensive: continuation tokens are followed for as many pages
//! as the response offers (capped at [`MAX_BROWSE_PAGES`]) and the loop stops on
//! a repeated token or on a page that adds no entries. If YouTube changes the
//! response shape, whatever entries were parsed so far are returned instead of
//! spinning forever.

use std::collections::HashSet;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::extractor::youtube;
use crate::extractor::Ctx;
use crate::Error;

/// Upper bound on `browse` requests for one playlist, so a malformed or
/// malicious continuation chain cannot loop forever.
pub const MAX_BROWSE_PAGES: usize = 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlaylistEntry {
    pub id: String,
    pub title: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Playlist {
    pub id: String,
    pub title: String,
    pub webpage_url: String,
    pub entries: Vec<PlaylistEntry>,
}

/// True for `youtube.com/playlist?list=...` and for watch URLs that carry a
/// `list=` parameter (including `youtu.be/ID?list=...`).
pub fn is_playlist_url(url: &str) -> bool {
    youtube::playlist_id(url).is_some()
}

/// Extract a YouTube playlist without resolving its videos.
pub fn extract_playlist(url: &str) -> Result<Playlist, Error> {
    extract_playlist_limited(url, None)
}

/// Extract at most `limit` entries. Useful for `--playlist-end`: pagination
/// stops as soon as the limit is reached instead of fetching every page.
pub fn extract_playlist_limited(url: &str, limit: Option<usize>) -> Result<Playlist, Error> {
    extract_playlist_with(&Ctx::new(), url, limit)
}

/// Extract with an explicit context (verbose logging, shared agent).
pub fn extract_playlist_with(
    ctx: &Ctx,
    url: &str,
    limit: Option<usize>,
) -> Result<Playlist, Error> {
    let id = youtube::playlist_id(url)
        .ok_or_else(|| Error::Unsupported(format!("not a YouTube playlist URL: {url}")))?;

    let mut playlist = Playlist {
        id: id.clone(),
        title: String::new(),
        webpage_url: format!("https://www.youtube.com/playlist?list={id}"),
        entries: Vec::new(),
    };

    let mut continuation: Option<String> = None;
    let mut seen_tokens: HashSet<String> = HashSet::new();
    let mut pages = 0usize;

    while pages < MAX_BROWSE_PAGES {
        let browse_id = (pages == 0).then(|| format!("VL{id}"));
        ctx.log(format!(
            "playlist: browse page {} ({} entries so far)",
            pages + 1,
            playlist.entries.len()
        ));
        let page = youtube::request_browse(ctx, browse_id.as_deref(), continuation.as_deref())?;
        pages += 1;

        if playlist.title.is_empty() {
            if let Some(title) = page.title {
                playlist.title = title;
            }
        }

        let before = playlist.entries.len();
        playlist.entries.extend(page.entries);

        if let Some(limit) = limit {
            if playlist.entries.len() >= limit {
                playlist.entries.truncate(limit);
                break;
            }
        }

        continuation = match page.continuation {
            Some(token) if !token.is_empty() && playlist.entries.len() > before => {
                seen_tokens.insert(token.clone()).then_some(token)
            }
            _ => None,
        };
        if continuation.is_none() {
            break;
        }
    }

    if playlist.title.is_empty() {
        playlist.title = format!("YouTube playlist {id}");
    }
    Ok(playlist)
}

/// Read a batch file: one URL per line, blank lines and `#` comments skipped.
/// Anything after the first whitespace on a line is ignored (a placeholder for
/// yt-dlp's per-line options, which are not implemented yet).
pub fn read_batch_file(path: impl AsRef<Path>) -> Result<Vec<String>, Error> {
    let text = std::fs::read_to_string(path)?;
    Ok(parse_batch_text(&text))
}

fn parse_batch_text(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            // Strip the BOM some Windows editors leave on the first line.
            let line = line.trim().trim_start_matches('\u{feff}').trim();
            if line.is_empty() || line.starts_with('#') {
                return None;
            }
            line.split_whitespace().next().map(str::to_string)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_playlist_urls() {
        for url in [
            "https://www.youtube.com/playlist?list=PL1234567890abcdef",
            "https://youtube.com/playlist?list=PL1234567890abcdef",
            "https://m.youtube.com/playlist?list=PL1234567890abcdef",
            "https://music.youtube.com/playlist?list=OLAK5uy_abc-123",
            "https://www.youtube.com/watch?v=4TqZZrLD6jI&list=PL1234567890abcdef",
            "https://www.youtube.com/watch?list=PL1234567890abcdef&index=2",
            "https://youtu.be/4TqZZrLD6jI?list=PL1234567890abcdef",
        ] {
            assert!(is_playlist_url(url), "should be a playlist: {url}");
        }

        for url in [
            "https://www.youtube.com/watch?v=4TqZZrLD6jI",
            "https://www.youtube.com/playlist",
            "https://www.youtube.com/playlist?list=",
            "https://www.youtube.com/results?list=PL1234567890abcdef",
            "https://example.com/playlist?list=PL1234567890abcdef",
            "https://youtu.be/4TqZZrLD6jI",
            "not a url",
        ] {
            assert!(!is_playlist_url(url), "should not be a playlist: {url}");
        }
    }

    #[test]
    fn batch_skips_blanks_comments_and_per_line_options() {
        let text = "\u{feff}# a comment\n\n  \nhttps://example.com/one\n\
                    https://example.com/two --format best\n   # indented comment\n\
                    https://example.com/three\n";
        assert_eq!(
            parse_batch_text(text),
            vec![
                "https://example.com/one",
                "https://example.com/two",
                "https://example.com/three",
            ]
        );
    }

    #[test]
    fn reads_batch_file_from_disk() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let path =
            std::env::temp_dir().join(format!("ytdlp-batch-{}-{nanos}.txt", std::process::id()));
        std::fs::write(
            &path,
            "# first\nhttps://example.com/a\n\nhttps://example.com/b\n",
        )
        .expect("write batch fixture");
        let urls = read_batch_file(&path).expect("read batch fixture");
        let _ = std::fs::remove_file(&path);
        assert_eq!(urls, vec!["https://example.com/a", "https://example.com/b"]);
    }

    #[test]
    fn parses_saved_browse_fixture_with_two_entries_and_continuation() {
        const FIXTURE: &str = r#"{
          "metadata": {"playlistMetadataRenderer": {"title": "Fixture playlist"}},
          "contents": {
            "twoColumnBrowseResultsRenderer": {
              "tabs": [{
                "tabRenderer": {
                  "content": {
                    "sectionListRenderer": {
                      "contents": [
                        {"itemSectionRenderer": {"contents": [
                          {"playlistVideoRenderer": {
                            "videoId": "aaaaaaaaaaa",
                            "title": {"runs": [{"text": "First video"}]},
                            "lengthText": {"simpleText": "3:45"}
                          }},
                          {"playlistVideoRenderer": {
                            "videoId": "bbbbbbbbbbb",
                            "title": {"simpleText": "Second video"},
                            "lengthText": {"simpleText": "1:02:03"}
                          }}
                        ]}},
                        {"continuationItemRenderer": {
                          "continuationEndpoint": {
                            "continuationCommand": {"token": "CONTINUATION_TOKEN_1"}
                          }
                        }}
                      ]
                    }
                  }
                }
              }]
            }
          }
        }"#;

        let page = youtube::parse_browse_page(FIXTURE).expect("fixture should parse");
        assert_eq!(page.title.as_deref(), Some("Fixture playlist"));
        assert_eq!(page.continuation.as_deref(), Some("CONTINUATION_TOKEN_1"));
        assert_eq!(page.entries.len(), 2);

        assert_eq!(page.entries[0].id, "aaaaaaaaaaa");
        assert_eq!(page.entries[0].title, "First video");
        assert_eq!(
            page.entries[0].url,
            "https://www.youtube.com/watch?v=aaaaaaaaaaa"
        );
        assert_eq!(page.entries[0].duration, Some(225.0));

        assert_eq!(page.entries[1].id, "bbbbbbbbbbb");
        assert_eq!(page.entries[1].title, "Second video");
        assert_eq!(page.entries[1].duration, Some(3723.0));
    }

    #[test]
    fn reads_android_page_header_title() {
        // This is the header shape the ANDROID `browse` client returns; the
        // older `playlistMetadataRenderer.title` path is covered above.
        const PAGE: &str = r#"{
          "header": {"pageHeaderRenderer": {"pageTitle": "Popular Music Videos"}},
          "contents": []
        }"#;
        let page = youtube::parse_browse_page(PAGE).expect("fixture should parse");
        assert_eq!(page.title.as_deref(), Some("Popular Music Videos"));
        assert!(page.entries.is_empty());
    }

    #[test]
    fn reads_nested_page_header_title() {
        const PAGE: &str = r#"{
          "header": {
            "pageHeaderRenderer": {
              "content": {
                "elementRenderer": {
                  "newElement": {
                    "type": {
                      "componentType": {
                        "model": {
                          "youtubeModel": {
                            "viewModel": {
                              "pageHeaderViewModel": {
                                "title": {
                                  "dynamicTextViewModel": {
                                    "text": {"content": "Nested title"}
                                  }
                                }
                              }
                            }
                          }
                        }
                      }
                    }
                  }
                }
              }
            }
          },
          "contents": []
        }"#;
        let page = youtube::parse_browse_page(PAGE).expect("fixture should parse");
        assert_eq!(page.title.as_deref(), Some("Nested title"));
    }

    #[test]
    fn parses_classic_continuation_page() {
        const PAGE: &str = r#"{
          "continuationContents": {"playlistVideoListContinuation": {
            "contents": [
              {"playlistVideoRenderer": {
                "videoId": "eeeeeeeeeee",
                "title": {"simpleText": "Third video"}
              }}
            ],
            "continuations": [
              {"nextContinuationData": {"continuation": "CONTINUATION_TOKEN_2"}}
            ]
          }}
        }"#;

        let page = youtube::parse_browse_page(PAGE).expect("fixture should parse");
        assert_eq!(page.entries.len(), 1);
        assert_eq!(page.entries[0].id, "eeeeeeeeeee");
        assert!(page.entries[0].duration.is_none());
        assert_eq!(page.continuation.as_deref(), Some("CONTINUATION_TOKEN_2"));
    }

    #[test]
    fn parses_alternate_renderer_shapes() {
        const FIXTURE: &str = r#"{
          "contents": [
            {"richItemRenderer": {"content": {"videoRenderer": {
              "videoId": "ccccccccccc",
              "title": {"runs": [{"text": "Rich item"}]},
              "lengthText": {"simpleText": "10:00"}
            }}}},
            {"lockupViewModel": {
              "contentId": "ddddddddddd",
              "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
              "metadata": {"lockupMetadataViewModel": {
                "title": {"content": "Lockup item"},
                "metadata": {"contentMetadataViewModel": {"metadataRows": [
                  {"metadataParts": [{"text": {"content": "Channel name"}}]},
                  {"metadataParts": [{"text": {"content": "2:30"}}]}
                ]}}
              }}
            }}
          ]
        }"#;

        let page = youtube::parse_browse_page(FIXTURE).expect("fixture should parse");
        assert_eq!(page.entries.len(), 2);
        assert_eq!(page.entries[0].title, "Rich item");
        assert_eq!(page.entries[0].duration, Some(600.0));
        assert_eq!(page.entries[1].id, "ddddddddddd");
        assert_eq!(page.entries[1].title, "Lockup item");
        assert_eq!(page.entries[1].duration, Some(150.0));
        assert!(page.continuation.is_none());
    }
}
