// The board's wire types, as the page imports them. They are generated from crates/nypi-board-proto
// into ./generated.ts by `cargo test -p nypi-board-proto` (decision D123), so a change on either
// side that the other does not follow fails a test: never mirror a wire type here by hand.
export * from "./generated";
