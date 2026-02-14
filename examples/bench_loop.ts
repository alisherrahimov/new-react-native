// Benchmark: tight numeric loop (sum 0..10_000_000)
let sum = 0;
let i = 0;
while (i < 10000000) {
  sum = sum + i;
  i = i + 1;
}
console.log(sum);
