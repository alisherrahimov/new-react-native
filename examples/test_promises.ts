// Test 1: Promise.resolve + .then
Promise.resolve(42).then((x: number) => {
  console.log(x); // 42
});

// Test 2: Promise chaining
Promise.resolve(1)
  .then((x: number) => x + 1)
  .then((x: number) => {
    console.log(x); // 2
  });

// Test 3: async/await
async function fetchData(): Promise<number> {
  return 42;
}

async function main(): Promise<void> {
  const val: number = await fetchData();
  console.log(val); // 42
}
main();

// Test 4: Promise.resolve with string
Promise.resolve("hello").then((s: string) => {
  console.log(s); // hello
});
