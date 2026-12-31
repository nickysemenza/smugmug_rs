# Changelog

All notable changes to this crate are recorded here. Add entries under `[Unreleased]` as you
make changes. `cargo release` turns that section into the version's section, and the release
workflow publishes it as the GitHub release notes for the version's tag.

## [Unreleased]

- Added `oauth1_request_token_with_url`, `oauth1_authorize_url_with_base` and
  `oauth1_access_token_with_url`; OAuth1 token requests now send `oauth_callback` and
  `oauth_verifier` in the `Authorization` header, disable redirects, enforce a timeout on
  native targets and omit raw response bodies from errors.
- Added `Client::get_binary_stream`, `DownloadedArchive`, `Image::from_uri`,
  `Image::download_archive_to_writer` and `Image::download_archive_to_writer_with_client` for
  streamed archive downloads that check `ArchivedSize` and `ArchivedMD5` (with new
  `ChecksumMismatch` and `SizeMismatch` errors).
- Native GET requests now follow redirects manually, re-signing OAuth1 headers for SmugMug
  and configured origins and omitting `Authorization` on redirects to other hosts.
- Added `v2::upload` (`UploadTarget`, `UploadMetadata`, `UploadRequest`, `UploadedImage`),
  `Client::upload_bytes`, `Client::upload_stream` and `Client::upload_file` to upload new images
  and replace existing images through `upload.smugmug.com` with `Content-MD5` and optional
  metadata headers.
- Added `RequestOutcome`, `SmugMugError::outcome` and `SmugMugError::retry_after_seconds`, plus
  additive `SmugMugError` variants (`ServiceUnavailable`, `UploadDeclined`, `Uncertain`,
  `InvalidInput`), to distinguish never-sent, declined and uncertain failures.
- Authenticated write requests (`POST`, `PATCH` and uploads) now check that the target matches
  the configured origin before signing, and server error messages are collapsed to a single line
  of at most 200 characters.
- Added `API_ORIGIN`, `UPLOAD_ORIGIN`, `ClientOrigins`, `ClientBuilder`, `Client::builder` and
  `Client::origins` to configure custom API/upload origins and a custom `User-Agent` used across
  all client requests and paged listings.

## [0.11.0] - 2026-11-27

- **Breaking:** replaced the unmaintained `chrono` crate with `jiff`. Every date/time field
  and method that returned `chrono::DateTime<Utc>` now returns `jiff::Timestamp`, and
  `jiff` is re-exported as `smugmug::jiff`. Dates are still saved as UTC RFC 3339 strings
  (`2026-08-08T21:49:34Z`), so JSON saved by older versions loads unchanged and JSON saved
  by this version loads in older versions.
  Browser (WASM) builds enable `jiff`'s `js` feature so the current time comes from
  JavaScript, as `chrono`'s `wasmbind` feature did before.
- Added WASM tests (`tests/wasm.rs`, run with `wasm-pack test --node -- --test wasm`) and a
  CI job that runs them.

## [0.10.0] - 2026-11-03

## [0.9.0] - 2026-11-03

- Fixed the build with `rand` 0.10 and `hmac` 0.13.
- **Behaviour change:** paged listings now send their query parameters on every page.
  Before, they were dropped from all requests, so `Node::children` type and sort filters had
  no effect. Callers that passed a narrow filter but relied on getting every child type back
  now get only the filtered type.
- Empty listings no longer fail to parse.
- `Image` has `date_time_original`, `serial`, `original_width`, `original_height` and
  `original_size`. They're optional, so JSON saved by older versions still loads.
- Added `Image::metadata`, `ImageMetadata` and `Album::images_with_metadata`.
- Added `Image::largest_video`, `LargestVideo` and `LargestVideo::download`.
- Added `Image::key_with_serial`.
- Added `User::deleted_albums` and `User::deleted_folders`.
- Added the `v2::oauth` module with public OAuth1 signing and login helpers.
- `Image::get_archive` returns `ClientNotFound` instead of panicking when the image has no
  client.
- `Node::create_album` returns the new `SmugMugError::NotAFolder` instead of panicking when
  the node can't have children.
- Response codes that aren't in `ApiErrorCodes` are returned as `ApiResponse` with SmugMug's
  message, instead of `ApiResponseCode`.
- `ApiErrorCodes::Conflict` is 409. It was 407.
- `Creds` debug output reports whether the token secret is set, rather than checking the
  access token.
- The `wasm32-unknown-unknown` target builds again. It enables getrandom's `wasm_js` backend.
