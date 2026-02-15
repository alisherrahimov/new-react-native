// Test string concatenation in methods
class Greeter {
  name: string;

  constructor(name: string) {
    this.name = name;
  }

  greet(): string {
    const n: string = this.name;
    console.log(n);
    const result: string = "Hello " + n;
    console.log(result);
    return result;
  }
}

const g = new Greeter("world");
console.log(g.name);
const r = g.greet();
console.log(r);
