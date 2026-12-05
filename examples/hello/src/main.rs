use std::collections::HashMap;
trait Shape { fn area(&self) -> f64; }
struct Sq(f64); struct Ci(f64);
impl Shape for Sq { fn area(&self) -> f64 { self.0 * self.0 } }
impl Shape for Ci { fn area(&self) -> f64 { 3.14159 * self.0 * self.0 } }
#[inline(never)] fn fib(n: u64) -> u64 { if n < 2 { n } else { fib(n-1) + fib(n-2) } }
fn main() {
    println!("hello from rust in flash!");
    let x: u64 = std::hint::black_box(0x1234_5678_9abc_def0);
    println!("u64 mul {} div {} rem {}", x.wrapping_mul(31), x / 7, x % 1000);
    let y: i32 = std::hint::black_box(-123456789);
    println!("i32 {} {} {} {}", y.wrapping_mul(1000), y / 7, y % 7, (y as u32) / 3);
    println!("float {:.5} {} {}", 2f64.sqrt(), 1.5f32 * 3.25, (0.1f64 + 0.2));
    let shapes: Vec<Box<dyn Shape>> = vec![Box::new(Sq(3.0)), Box::new(Ci(2.0))];
    for s in &shapes { println!("area {:.3}", s.area()); }
    let mut m = HashMap::new();
    for i in 0..100u32 { *m.entry(i % 7).or_insert(0u32) += i; }
    let mut v: Vec<_> = m.into_iter().collect(); v.sort();
    println!("map {:?}", v);
    println!("fib(20) = {}", fib(std::hint::black_box(20)));
    println!("clz {} ctz {} pop {}", y.leading_zeros(), y.trailing_zeros(), y.count_ones());
    let s: String = "Ünïcödé ✓".chars().rev().collect();
    println!("rev {}", s);
    println!("time {:?}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() > 1_600_000_000));
}
