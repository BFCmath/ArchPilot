package app

import worker "fixture/service"

type Runnable interface { Run() string }
type App struct{}
func (App) Run() string { return worker.Run() }
