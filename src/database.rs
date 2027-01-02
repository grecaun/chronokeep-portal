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

use crate::objects::{read, setting};
use crate::network::api;
use crate::reader;
use std::fmt;

pub mod sqlite;

#[derive(Debug)]
pub enum DBError {
    ConnectionError(String),
    InvalidVersionError(String),
    DatabaseTooNew(String),
    MutexError(String),
    DataRetrievalError(String),
    DataInsertionError(String),
    DataDeletionError(String),
    NotFound,
}

impl std::error::Error for DBError {}

impl fmt::Display for DBError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            DBError::ConnectionError(val) => write!(f, "Connection Error: {val}"),
            DBError::InvalidVersionError(val) => write!(f, "Invalid Database Version: {val}"),
            DBError::DatabaseTooNew(val) => write!(f, "Database Version Too New: {val}"),
            DBError::MutexError(val) => write!(f, "Mutex Error: {val}"),
            DBError::DataRetrievalError(val) => write!(f, "Error Retrieving Data: {val}"),
            DBError::DataInsertionError(val) => write!(f, "Error Inserting Data: {val}"),
            DBError::DataDeletionError(val) => write!(f, "Error Deleting Data: {val}"),
            DBError::NotFound => write!(f, "Data Not Found"),
        }
    }
}

pub trait Database {
    // Setup functions
    fn setup(&mut self) -> Result<(), DBError>;
    // Application settings
    fn set_setting(&mut self, setting: &setting::Setting) -> Result<setting::Setting, DBError>;
    fn get_setting(&self, name: &str) -> Result<setting::Setting, DBError>;
    // Reader information
    fn save_reader(&mut self, reader: &reader::Reader) -> Result<i64, DBError>;
    fn get_reader(&self, id: &i64) -> Result<reader::Reader, DBError>;
    fn get_readers(&self) -> Result<Vec<reader::Reader>, DBError>;
    fn delete_reader(&mut self, id: &i64) -> Result<usize, DBError>;
    // API information
    fn save_api(&mut self, api: &api::Api) -> Result<i64, DBError>;
    fn get_apis(&self) -> Result<Vec<api::Api>, DBError>;
    fn delete_api(&mut self, id: &i64) -> Result<usize, DBError>;
    // Information gathered from readers
    fn save_reads(&mut self, reads: &Vec<read::Read>) -> Result<usize, DBError>;
    fn get_reads(&self, start: i64, end: i64) -> Result<Vec<read::Read>, DBError>;
    fn get_all_reads(&self) -> Result<Vec<read::Read>, DBError>;
    fn delete_reads(&mut self, start: i64, end: i64) -> Result<usize, DBError>;
    fn delete_all_reads(&mut self) -> Result<usize, DBError>;
    fn reset_reads_upload(&mut self) -> Result<usize, DBError>;
    fn get_not_uploaded_reads(&self) -> Result<Vec<read::Read>, DBError>;
    fn update_reads_status(&mut self, reads: &Vec<read::Read>) -> Result<usize, DBError>;
    /// Up to `limit` reads, oldest first, not yet sent to the API with id `api_id`. Only
    /// ones saved while uploading to it was on.
    fn get_reads_not_uploaded_to(&self, api_id: i64, limit: usize) -> Result<Vec<read::Read>, DBError>;
    /// Like get_reads_not_uploaded_to, but only reads with an id after `after_id`.
    fn get_reads_not_uploaded_to_after(&self, api_id: i64, after_id: i64, limit: usize) -> Result<Vec<read::Read>, DBError>;
    /// Records that `reads` were sent to the API with id `api_id` and updates their
    /// uploaded flag. Returns how many weren't already recorded.
    fn mark_reads_uploaded_to(&mut self, api_id: i64, reads: &Vec<read::Read>) -> Result<usize, DBError>;
}
