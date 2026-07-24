namespace Fixture.Service;
public class Worker {
    public virtual string Run() => "csharp";
    public virtual string Run(string suffix) => "csharp" + suffix;
}
