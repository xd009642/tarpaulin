#[inline(never)]
fn visit(value: usize) {
    println!("visit {value}");
}

fn main() {
    for i in 0..3 {
        visit(i);
    }
}
