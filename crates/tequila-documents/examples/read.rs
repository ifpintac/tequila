//! What the Assistant would be given of a file, printed:
//!
//! ```text
//! cargo run --release -p tequila-documents --example read -- FILE [FOLDER]
//! ```
//!
//! With a FOLDER, the pictures are written there to be looked at.

use tequila_documents::{read, size, Piece};

fn main() {
    let mut arguments = std::env::args().skip(1);
    let Some(file) = arguments.next() else {
        eprintln!("read FILE [FOLDER FOR ITS PICTURES]");
        std::process::exit(2);
    };
    let folder = arguments.next();
    let start = std::time::Instant::now();
    let document = match read(std::path::Path::new(&file), &Default::default(), &Default::default()) {
        Ok(document) => document,
        Err(why) => {
            println!("{why}");
            std::process::exit(1);
        }
    };
    println!("{} \u{b7} {} \u{b7} {}, read in {:.2?}", document.what, document.extent, size(document.bytes), start.elapsed());
    for note in &document.notes {
        println!("Note: {note}");
    }
    for (n, piece) in document.pieces.iter().enumerate() {
        match piece {
            Piece::Text(text) => println!("{text}"),
            Piece::Picture(picture) => {
                println!("{picture:?}");
                if let Some(folder) = &folder {
                    let path = std::path::Path::new(folder).join(format!("{}.png", n + 1));
                    if let Err(error) = std::fs::write(&path, &picture.png) {
                        eprintln!("{}: {error}", path.display());
                    }
                }
            }
        }
    }
}
