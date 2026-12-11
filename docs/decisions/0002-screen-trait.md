# 2. The player draws through a `Screen` trait

Status: accepted (#20)

The video decoder used egui and wgpu types directly, so it could not run without a
window.

Decision: the player hands frames to a `Screen` trait. Textures are opaque
(`Arc<dyn Any + Send + Sync>`). `ommata-render` implements it for egui and wgpu.
Pictures use a plain `Bitmap`, background threads wake the UI through a `Waker`, and
geometry uses `emath`.

Consequences: the player is testable on the CPU path and can be embedded in another
app (#17). Implementations downcast the opaque texture.
