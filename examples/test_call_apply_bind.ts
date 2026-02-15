// Test .call() and .bind()
function greet(greeting: string) {
  return greeting;
}

// .call() — skip thisArg, pass remaining args
console.log(greet.call(null, "hello from call")); // hello from call

// .bind() — returns the function itself (simplified)
const bound = greet.bind(null);
console.log(bound("hello from bind")); // hello from bind

// Test .call() with multiple args
function add(a: number, b: number) {
  return a + b;
}
console.log(add.call(null, 3, 4)); // 7

// Arrow this in class method
class Counter {
  count: number;
  constructor() {
    this.count = 0;
  }
  getCount() {
    return this.count;
  }
  increment() {
    this.count = this.count + 1;
    return this.count;
  }
}

const c = new Counter();
console.log(c.increment()); // 1
console.log(c.increment()); // 2
console.log(c.getCount()); // 2
