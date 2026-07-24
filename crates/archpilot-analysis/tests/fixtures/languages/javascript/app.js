import { Worker as JobWorker } from "./service.js";
export class App extends JobWorker { execute() { return this.run(); } }
