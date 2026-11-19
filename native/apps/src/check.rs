mod common;
fn main() {
    let product = if std::env::args().any(|arg| arg == "--analysis-ui") {
        vna_ui::Product::Analysis
    } else {
        vna_ui::Product::Test
    };
    common::main(product, vna_ui::run);
}
