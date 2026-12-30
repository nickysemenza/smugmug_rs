# Changelog

All notable changes to this crate are recorded here. Add entries under `[Unreleased]` as you
make changes. `cargo release` turns that section into the version's section, and the release
workflow publishes it as the GitHub release notes for the version's tag.

## [Unreleased]

- Added `v2::upload` (`UploadTarget`, `UploadMetadata`, `UploadRequest`, `UploadedImage`),
  `Client::upload_bytes`, `Client::upload_stream`, `Client::upload_file`,
  `Album::upload_bytes`, `Album::upload_file`, `Image::replace_bytes` and `Image::replace_file`
  to upload new images and replace existing images through `upload.smugmug.com` with
  `Content-MD5`, optional metadata headers and `stat: "fail"` handling.
- Added `RequestOutcome` and `SmugMugError::outcome` / `retry_after_seconds`, plus additive
  `SmugMugError` variants (`UploadDeclined`, `Uncertain`, `ServiceUnavailable`,
  `ChecksumMismatch`, `SizeMismatch`, `InvalidInput`), so callers can tell never-sent,
  declined and uncertain failures apart before retrying uploads.
- Added `Client::get_binary_stream`, `DownloadedArchive`, `Image::from_uri`,
  `Image::download_archive_to_writer` and `Image::download_archive_to_writer_with_client` for
  streamed archive downloads that check `ArchivedSize` and `ArchivedMD5`.
- Added `ClientOrigins`, `ClientBuilder`, `Client::builder` and `Client::with_origins` to
  configure injectable API/upload origins and a custom `User-Agent`.
- Added `User::albums`, `User::albums_with_client`, `Album::from_uri`, `Album::images_from_uri`,
  `Node::album_uri`, `Node::create_album_node`, `Node::create_album_node_with_client`,
  `Image::web_uri` and `Image::canonical_image_uri`.
- Added `oauth1_authorization_header_with_params`, `oauth1_request_token_with_url`,
  `oauth1_authorize_url_with_base` and `oauth1_access_token_with_url`; OAuth1 token
  requests now send `oauth_callback` and `oauth_verifier` in the `Authorization` header,
  disable redirects, enforce a timeout, and omit raw response bodies from errors.
- Authenticated write requests (`POST`, `PATCH`, upload) now verify the target origin matches
  the configured API or upload origin before signing, and server error messages on API and
  upload responses are collapsed to a single line of at most 200 characters.
- Manual redirect handling on native targets re-signs OAuth1 headers for SmugMug hosts and
  omits `Authorization` when following a redirect to a non-SmugMug host.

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
