//! Spillway core - Google Drive enumeration, downloading, and sync.
//!
//! All network, disk, and database work lives here. The Tauri command layer is a
//! thin consumer of this crate and holds no transfer logic.

pub mod app_state;
pub mod auth;
pub mod commands;
pub mod control;
pub mod drive;
pub mod engine;
pub mod fsops;
pub mod net;
pub mod store;
pub mod upload;
pub mod upload_commands;
