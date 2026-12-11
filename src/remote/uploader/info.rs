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

use crate::remote::uploader::Status;

#[derive(Clone)]
pub struct UploadInfo {
    pub status: Status,
    /// Failed requests in a row, over every API. Back to 0 once they work again.
    pub errors: usize,
    /// Failed requests since portal started.
    pub total_errors: usize,
}

impl UploadInfo {
    pub fn new(
        status: Status,
        errors: usize,
        total_errors: usize,
    ) -> Self {
        Self {
            status,
            errors,
            total_errors
        }
    }

    pub fn update_status(
        &mut self,
        status: Status,
        errors: usize,
    ) {
        self.status = status;
        self.errors = errors;
    }

    /// Adds newly failed requests to the total. Before, the running count was added
    /// at every status update, so the total climbed far faster than requests failed.
    pub fn add_errors(&mut self, new_errors: usize) {
        self.total_errors += new_errors;
    }
}
