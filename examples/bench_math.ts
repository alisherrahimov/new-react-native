// Benchmark: heavy arithmetic (simulated physics step)
let x = 0.0;
let v = 1.0;
let i = 0;
while (i < 5000000) {
  v = v + 0.001 * (0.0 - x);
  x = x + v * 0.01;
  i = i + 1;
}
console.log(x);
