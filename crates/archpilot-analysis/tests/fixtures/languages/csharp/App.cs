using JobWorker = Fixture.Service.Worker;
namespace Fixture.App;
interface IRunnable { string Run(); }
class App : JobWorker, IRunnable { public override string Run() => base.Run(); }
