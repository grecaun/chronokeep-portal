/*
Chronokeep Portal - RFID Tag Reading Software
Copyright (C) 2026 James Sentinella

This program is free software: you can redistribute it and/or modify
it under the terms of the GNU Affero General Public License as published by
the Free Software Foundation, either version 3 of the License, or
(at your option) any later version.

This program is distributed in the hope that it will be useful,
but WITHOUT ANY WARRANTY; without even the implied warranty of
MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
GNU Affero General Public License for more details.

You should have received a copy of the GNU Affero General Public License
along with this program.  If not, see <https://www.gnu.org/licenses/>.
 */

//! The page's icons.

use crate::web::{icon, PAGE};

#[test]
fn icons_match_their_content_type() {
    for path in ["/favicon.ico", "/icon-192.png", "/apple-touch-icon.png", "/apple-touch-icon-precomposed.png"] {
        let (kind, data) = icon(path).unwrap_or_else(|| panic!("{path} is missing"));
        match kind {
            "image/x-icon" => assert!(data.starts_with(&[0, 0, 1, 0]), "{path}"),
            "image/png" => assert!(data.starts_with(&[0x89, 0x50, 0x4e, 0x47]), "{path}"),
            other => panic!("{path} has unexpected type {other}"),
        }
    }
}

#[test]
fn every_icon_the_page_links_to_exists() {
    let mut found = 0;
    for line in PAGE.lines().filter(|l| l.starts_with("<link rel=") && l.contains("icon")) {
        let href = line.split("href=\"").nth(1).and_then(|s| s.split('"').next()).unwrap();
        assert!(icon(href).is_some(), "{href}");
        found += 1;
    }
    assert_eq!(found, 3);
}

#[test]
fn other_paths_are_not_icons() {
    for path in ["", "/", "/favicon", "/FAVICON.ICO", "/icons/favicon.ico", "/../favicon.ico", "/api/info"] {
        assert!(icon(path).is_none(), "{path:?}");
    }
}
