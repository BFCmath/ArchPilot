from service import Worker as JobWorker

class Base:
    def run(self): raise NotImplementedError

class App(Base):
    def run(self):
        return JobWorker().run()
