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

use std::sync::{Arc, Mutex};
use std::time::Duration;
use reqwest::{header::{HeaderMap, HeaderValue, AUTHORIZATION, CONNECTION, CONTENT_TYPE}, StatusCode};

use crate::{database::{sqlite, Database}, network::api, objects::read, remote::{requests, responses}};

pub(crate) const NUMBER_READS_PER_UPLOAD: usize = 100;

/// HTTP client that doesn't keep connections open between requests.
pub fn http_client(timeout: Duration) -> reqwest::Result<reqwest::blocking::Client> {
    let mut headers = HeaderMap::new();
    // Ask the server to close its end once it has responded.
    headers.insert(CONNECTION, HeaderValue::from_static("close"));
    reqwest::blocking::ClientBuilder::new()
        .timeout(timeout)
        .connect_timeout(timeout)
        // Keep no idle connections: each one closes once its response is read.
        .pool_max_idle_per_host(0)
        .default_headers(headers)
        .build()
}

/// Why a request to upload reads failed.
#[derive(Debug, Clone, PartialEq)]
pub enum UploadFailure {
    /// The API couldn't be reached, timed out, had a server error, didn't accept the
    /// key or address, or the request couldn't be made. Nothing is wrong with the reads,
    /// so they're worth trying again later, but not straight away.
    Unavailable(String),
    /// The API answered but didn't take the reads: another 4xx answer, or it saved a
    /// different number of reads than were sent.
    Rejected(String),
}

impl std::fmt::Display for UploadFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            UploadFailure::Unavailable(m) => write!(f, "unavailable: {m}"),
            UploadFailure::Rejected(m) => write!(f, "rejected: {m}"),
        }
    }
}

/// Sends one request with `reads` to `api`. Returns how many reads the API says
/// it saved.
pub fn post_reads(
    http_client: &reqwest::blocking::Client,
    api: &api::Api,
    reads: &[read::Read],
) -> Result<usize, UploadFailure> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    // A key with characters a header can't hold (say, a pasted newline) can't be sent.
    let auth = HeaderValue::from_str(&format!("Bearer {}", api.token().trim()))
        .map_err(|_| UploadFailure::Unavailable(String::from("the API key has characters that can't be sent")))?;
    headers.insert(AUTHORIZATION, auth);
    let response = http_client.post(format!("{}reads/add", api.uri()))
        .headers(headers)
        .json(&requests::UploadReadsRequest {
            dev: String::from(api.device_name()),
            reads: reads.to_vec(),
        })
        .send()
        .map_err(|e| UploadFailure::Unavailable(format!("error trying to talk to api: {e}")))?;
    let status = response.status();
    if status == StatusCode::OK {
        let body: responses::UploadReadsResponse = response.json()
            .map_err(|e| UploadFailure::Unavailable(format!("error trying to parse response from api: {e}")))?;
        return Ok(body.count)
    }
    // A key the API doesn't accept, or a wrong address, says nothing about the reads. Before,
    // these counted as the API turning down every read, so after its key was accepted again
    // the reads it had missed weren't sent until portal restarted.
    let refuses_everything = matches!(status, StatusCode::UNAUTHORIZED | StatusCode::PAYMENT_REQUIRED | StatusCode::FORBIDDEN
        | StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED | StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS);
    if status.is_server_error() || refuses_everything {
        return Err(UploadFailure::Unavailable(format!("invalid status code: {status}")))
    }
    Err(UploadFailure::Rejected(format!("invalid status code: {status}")))
}

/// What came of uploading reads to one API.
#[derive(Debug, Default)]
pub struct UploadOutcome {
    /// Reads the API took, marked uploaded.
    pub uploaded: Vec<read::Read>,
    /// Reads the API turned down even when sent on their own, so sending them
    /// again won't help.
    pub rejected: Vec<read::Read>,
    /// Failed requests.
    pub errors: usize,
    /// Stopped before every read was dealt with: the API was unavailable, or
    /// `keep_going` said to stop.
    pub stopped: bool,
    /// Why the API was unavailable, if it was.
    pub unavailable: Option<String>,
}

fn mark_uploaded(read: &read::Read) -> read::Read {
    let mut r = read.clone();
    r.set_uploaded(read::READ_UPLOADED_TRUE);
    r
}

/// Uploads `reads` to `api` in batches of NUMBER_READS_PER_UPLOAD, checking
/// `keep_going` before each request. Stops at the first sign the API is
/// unavailable instead of trying every batch. A batch the API turns down is sent
/// again one read at a time, so one bad read can't hold the rest back.
pub fn upload_reads_to(
    http_client: &reqwest::blocking::Client,
    api: &api::Api,
    reads: &[read::Read],
    keep_going: &dyn Fn() -> bool,
) -> UploadOutcome {
    let mut out = UploadOutcome::default();
    for batch in reads.chunks(NUMBER_READS_PER_UPLOAD) {
        if !keep_going() {
            out.stopped = true;
            return out;
        }
        let failure = match post_reads(http_client, api, batch) {
            Ok(count) if count == batch.len() => {
                out.uploaded.extend(batch.iter().map(mark_uploaded));
                continue;
            },
            Ok(count) => UploadFailure::Rejected(format!("count doesn't match. {count} uploaded, expected {}", batch.len())),
            Err(e) => e,
        };
        println!("Error uploading reads to {}: {failure}", api.nickname());
        out.errors += 1;
        if let UploadFailure::Unavailable(reason) = failure {
            out.unavailable = Some(reason);
            out.stopped = true;
            return out;
        }
        if batch.len() == 1 {
            out.rejected.push(batch[0].clone());
            continue;
        }
        // Find the reads it won't take.
        for one in batch {
            if !keep_going() {
                out.stopped = true;
                return out;
            }
            match post_reads(http_client, api, std::slice::from_ref(one)) {
                Ok(1) => out.uploaded.push(mark_uploaded(one)),
                Ok(_) | Err(UploadFailure::Rejected(_)) => {
                    println!("{} turned down the read of {} at {}.{:03}.", api.nickname(), one.chip(), one.seconds(), one.milliseconds());
                    out.rejected.push(one.clone());
                },
                Err(UploadFailure::Unavailable(reason)) => {
                    println!("Error uploading reads to {}: unavailable: {reason}", api.nickname());
                    out.unavailable = Some(reason);
                    out.errors += 1;
                    out.stopped = true;
                    return out;
                },
            }
        }
    }
    out
}

/// The saved API with `api`'s id, if it still has the same address and key.
pub(crate) fn saved_unchanged(sq: &sqlite::SQLite, api: &api::Api) -> Option<api::Api> {
    sq.get_apis().ok()?.into_iter().find(|a| a.id() == api.id() && a.uri() == api.uri() && a.token() == api.token())
}

/// Whether reads should still go to `api`: it's saved, turned on, and hasn't been
/// pointed somewhere else. Checked before each upload request, so nothing more is
/// sent to an API turned off part way through. Don't call with the database locked.
pub fn still_wanted(sqlite: &Arc<Mutex<sqlite::SQLite>>, api: &api::Api) -> bool {
    match sqlite.lock() {
        Ok(sq) => saved_unchanged(&sq, api).is_some_and(|a| a.enabled()),
        Err(_) => false,
    }
}

/// Records that `api` has `reads`. Does nothing if the API was removed or given
/// another address or key during the upload: these reads went to the old one, and
/// recording them would keep them from ever being sent to the new one. Returns
/// whether they were recorded.
pub fn record_uploaded(sqlite: &Arc<Mutex<sqlite::SQLite>>, api: &api::Api, reads: &Vec<read::Read>) -> bool {
    let Ok(mut sq) = sqlite.lock() else { return false };
    if saved_unchanged(&sq, api).is_none() {
        println!("{} was changed or removed during the upload.", api.nickname());
        return false;
    }
    match sq.mark_reads_uploaded_to(api.id(), reads) {
        Ok(_) => true,
        Err(e) => {
            println!("Error updating uploaded reads: {e}");
            false
        },
    }
}

/// Uploads every read, returning the reads the API took and the number of failed
/// requests.
#[cfg(test)]
pub fn upload_all_reads(
    http_client: &reqwest::blocking::Client,
    api: &api::Api,
    reads: Vec<read::Read>
) -> (Vec<read::Read>, usize)
{
    let out = upload_reads_to(http_client, api, &reads, &|| true);
    (out.uploaded, out.errors)
}

/// Uploads every read saved while uploading was on to each enabled Chronokeep Remote API
/// (the screen's Manual Upload). The database is locked only to load the reads and to record
/// which were uploaded, never during the upload, and no other lock is needed, so
/// readers and everything else keep running while it uploads. Returns the number
/// of failed upload requests. Stops when `keep_going` says to, as when portal is stopping:
/// before, it carried on, so a stop waited its full limit for the screen and then cut the
/// upload off without recording what had been sent.
pub fn upload_saved_reads(
    http_client: &reqwest::blocking::Client,
    sqlite: &Arc<Mutex<sqlite::SQLite>>,
    keep_going: &dyn Fn() -> bool,
) -> usize {
    let uploads = {
        let Ok(sq) = sqlite.lock() else { return 0 };
        let apis: Vec<api::Api> = match sq.get_apis() {
            Ok(apis) => apis.into_iter().filter(|a| {
                (a.kind() == api::API_TYPE_CHRONOKEEP_REMOTE || a.kind() == api::API_TYPE_CHRONOKEEP_REMOTE_SELF) && a.enabled()
            }).collect(),
            Err(e) => {
                println!("error getting apis: {e}");
                return 0;
            }
        };
        if apis.is_empty() {
            return 0;
        }
        let mut uploads: Vec<(api::Api, Vec<read::Read>)> = Vec::new();
        for api in apis {
            match sq.get_reads_while_uploading(api.id()) {
                Ok(reads) => uploads.push((api, reads)),
                Err(e) => {
                    println!("Error geting reads to upload. {e}");
                    return 0;
                }
            }
        }
        uploads
    };
    let mut errors = 0;
    for (api, reads) in &uploads {
        if !keep_going() {
            break;
        }
        if reads.is_empty() {
            continue;
        }
        println!("Uploading {} reads to {} at {}", reads.len(), api.nickname(), api.uri());
        let outcome = upload_reads_to(http_client, api, reads, &|| keep_going() && still_wanted(sqlite, api));
        println!("Uploaded {} reads to {} at {}. Error count: {}", outcome.uploaded.len(), api.nickname(), api.uri(), outcome.errors);
        errors += outcome.errors;
        record_uploaded(sqlite, api, &outcome.uploaded);
    }
    errors
}

#[cfg(test)]
pub(crate) mod tests;
