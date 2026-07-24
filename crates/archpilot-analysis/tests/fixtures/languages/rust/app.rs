use crate::service::Worker as JobWorker;
trait Runnable { fn run(&self) -> &'static str; }
struct App(JobWorker);
impl Runnable for App { fn run(&self) -> &'static str { self.0.run() } }
