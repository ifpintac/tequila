fn main() {
    let folder = std::env::args().nth(2);
    let start = std::time::Instant::now();
    let read = tequila_documents::read(std::path::Path::new(&std::env::args().nth(1).unwrap()), &Default::default(), &Default::default());
    match read {
        Err(e) => println!("{e}"),
        Ok(d) => {
            println!("{} · {} · {} in {:?}\nnotes {:?}", d.what, d.extent, tequila_documents::size(d.bytes), start.elapsed(), d.notes);
            for p in &d.pieces {
                match p {
                    tequila_documents::Piece::Text(t) => println!("{}", t.chars().take(900).collect::<String>()),
                    tequila_documents::Piece::Picture(p) => {
                        println!("<{p:?}>");
                        if let Some(f) = &folder { std::fs::write(format!("{f}/{}.png", p.label.replace(' ', "-")), &p.png).unwrap(); }
                    }
                }
            }
        }
    }
}
