// Test arrow functions inheriting this
class Timer {
  name: string;

  constructor(name: string) {
    this.name = name;
  }

  greet() {
    const arrow = () => {
      return this.name;
    };
    return arrow();
  }
}

const t = new Timer("world");
console.log(t.greet()); // should print "world"
