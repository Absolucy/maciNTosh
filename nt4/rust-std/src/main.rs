use std::sync::Mutex;

fn main() {
    let args: Vec<_> = std::env::args_os().collect();
    let values = Mutex::new(vec![4, 1, 3, 2]);
    let mut numbers = values.lock().unwrap();
    numbers.sort_unstable();
    println!("NT4 Rust std: {} args, {numbers:?}", args.len());
    if let Some(path) = args.get(1) {
        let data = std::fs::read(path).unwrap();
        println!("Read {} bytes", data.len());
    }
}
