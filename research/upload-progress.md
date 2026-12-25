# Upload progress for sent files (#35)

Checked on 24/12/2026 against presage 529da9b and libsignal-service-rs bd40cb4 (the
revisions in `Cargo.toml`).

## What can be done without patches

Nothing at byte level.

- presage's `Manager::upload_attachments` uploads every file at once (`join_all`) and
  returns when all are done. `Manager::upload_attachment` (one file) is public too.
- libsignal-service-rs `MessageSender::upload_attachment` pads, encrypts in memory, asks
  for an upload form, then calls `upload_attachment_v4`. The form, the resumable URL and
  the upload calls are `pub(crate)`. presage's `new_message_sender` is private.
- The upload itself can't be watched from outside. `upload_to_cdn2` and `upload_to_cdn3`
  (`src/push_service/cdn.rs`) read the whole reader into a `Vec` first (to digest it),
  then send that `Vec` as the request body. Wrapping the reader would count the copy
  into memory, not bytes on the network.

So, unpatched, Lunfa can only report **per file**: call `upload_attachment` for each file
(still concurrently) and report each as it finishes ("2 of 3 uploaded"). That says
nothing for a single large video, which is where progress matters most.

## The smallest patch for real progress

Two small patches, through Lunfa's forks (`SPEC.md`, D2). Done 25/12/2026: see
`docs/forks.md`.

1. **libsignal-service-rs** (about 40 lines, two files):
   - `src/push_service/cdn.rs`: in `upload_to_cdn2` and `upload_to_cdn3`, send the
     digested buffer as `reqwest::Body::wrap_stream` over 64 KiB chunks, calling an
     optional `progress: Option<&(dyn Fn(u64) + Send + Sync)>` with the bytes handed on
     so far. Keep `Content-Length` explicit, because a streamed body has none.
     `upload_attachment_v4` takes the callback and passes it on.
   - `src/sender.rs`: a new `MessageSender::upload_attachment_with_progress(spec,
     contents, csprng, progress)`. The old `upload_attachment` calls it with `None`, so
     no existing caller changes.
2. **presage** (about 15 lines, one file): `Manager::upload_attachment_with_progress` in
   `presage/src/manager/registered.rs`, passing the callback through. Or make
   `new_message_sender` public, which is smaller but exposes more.

Byte counts are bytes handed to hyper, so they run slightly ahead of the network
(socket buffers). That's fine for a progress bar. Uploads aren't resumable yet either:
libsignal-service-rs has a TODO for it in `upload_attachment`.

Both changes are generic and could be offered upstream later, but not now (CLAUDE.md:
no outreach for now).

## Recommendation

Wait for Nico's call on the fork patches. Until then, per-file progress isn't worth a
new event: most sends are one or two photos, which upload in a second or two.
