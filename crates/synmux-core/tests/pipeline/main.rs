// Runs the engine against the real tools. Clips are made with ffmpeg into build/test; a test is skipped
// (with a message) when a tool it needs is missing. Tests that start encoders hold one lock: they run one
// after the other (16 GB of RAM).
mod audio;
mod burn;
mod card;
mod chunks;
mod edits;
mod encoders;
mod extract;
mod failures;
mod filter_script;
mod filters;
mod hdr;
mod models;
mod mp4;
mod mux;
mod preview;
mod pytorch;
mod rate;
mod sdr;
mod sources;
mod support;
mod tensorrt;
mod timing;
mod trim;
mod trim_copy;
