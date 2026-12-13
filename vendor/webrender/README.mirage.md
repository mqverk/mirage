# Vendored webrender 0.70.1

Source: crates.io `webrender` 0.70.1, unmodified except for one arm in
`src/quad.rs` (line ~2112):

```rust
-        RenderTaskId::INVALID => TextureSource::Invalid,
+        binding if binding == RenderTaskId::INVALID => TextureSource::Invalid,
```

`RenderTaskId` is not structurally matchable, and rustc >= 1.95 rejects
non-structural constants in patterns as a hard error (`E0158`-class). Servo 0.9
pins webrender 0.70.1, so the workspace patches it in via `[patch.crates-io]`.

Remove this patch once servo ships a webrender that compiles on current rustc.
