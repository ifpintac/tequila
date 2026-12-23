# Tequila's change to eframe 0.29.1

eframe puts every finished frame up with `SwapBuffers`. While the screen is
off there is nowhere to put it, and with the window drawn by the NVIDIA card
that is also rendering, each one kept the driver from taking other work for a
quarter of a second and more. Measured on a Core i9-14900HX and an RTX 4070
laptop (driver 621.40, Windows 11): once the screen had gone off, a final
render on Tequila's renderer on the graphics card took 38 to 44 s in place of
13.5 s, the card idle for most of it. Finishing or flushing the frame first,
or presenting without waiting for the screen, changed nothing; not presenting
gave the time back (14.7 s). eframe has no way to do that.

The change (marked "TEQUILA PATCH"): `eframe::set_presenting(false)` leaves
out the swap, in both places `src/native/glow_integration.rs` has one, until
it is set again; `src/native/presenting.rs` holds the switch, and `src/lib.rs`
exports it. Everything else goes on as before: the application is updated,
and its frame drawn. The windows keep the last picture put up. Tequila sets it
in `app/src/screen.rs`.

The library is otherwise upstream's, unchanged. Licence: MIT OR Apache-2.0
(the texts in `LICENSE.MIT` and `LICENSE.APACHE`, from the egui repository at
0.29.1).
