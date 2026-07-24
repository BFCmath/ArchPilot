import { Worker as JobWorker } from "./service";
interface Runnable { run(): string; }
export class App implements Runnable {
  run(): string { return new JobWorker().run(); }
}
