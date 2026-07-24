package fixture.app;
import fixture.service.Worker;
interface Runnable { String run(); }
class App extends Worker implements Runnable {
    public String run() { return super.run(); }
}
