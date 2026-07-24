<?php
namespace Fixture\App;
use Fixture\Service\Worker as JobWorker;
interface Runnable { public function run(): string; }
class App extends JobWorker implements Runnable {}
