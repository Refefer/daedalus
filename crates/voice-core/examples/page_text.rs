//! What `web_fetch` makes of a saved page: `cargo run -p voice-core --example page_text -- page.html`.
//! Prints the extractor's counts, then the text the model would read.

use voice_core::html_text::{Config, HtmlText};

fn main() {
    let path = std::env::args().nth(1).expect("usage: page_text FILE.html");
    let bytes = std::fs::read(&path).expect("can't read the file");
    let mut html = HtmlText::new(Config::default());
    // In pieces, as the device reads them.
    for chunk in bytes.chunks(4096) {
        if !html.feed(chunk) {
            break;
        }
    }
    let extract = html.finish();
    eprintln!("{:?}", extract.stats);
    eprintln!("title: {:?}; {} links; {} structured", extract.title, extract.links.len(), extract.structured.len());
    println!("{}", extract.text);
}
