# Fuzz targets

`message` feeds arbitrary bytes to `Message::decode`, then re-encodes and
re-decodes every accepted message. It also runs the same bytes behind a valid
`RPLD` + version envelope so the decoder sees more than envelope rejections.

```sh
cargo +nightly fuzz run message -- -max_total_time=60
```

Findings are crashes or assertion failures, not "no output". A clean run of
1,528,923 executions was recorded on 2026-12-08. Add a regression test for every
crash before fixing it.
