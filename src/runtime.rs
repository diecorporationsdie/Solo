//! Фоновый tokio-рантайм: единственный экземпляр, разделяемый GUI и CLI.

use std::sync::{Arc, Mutex};
use std::thread;

use anyhow::Result;
use tokio::runtime::{Handle, Runtime};

use crate::llama_runner::{Runner, ServerParams};
use crate::storage::Paths;
use crate::tasks::TaskEngine;

/// Мост между синхронным GUI и асинхронным рантаймом.
pub struct Core {
    handle: Handle,
    pub runner: Runner,
    pub tasks: Option<TaskEngine>,
    /// Модель, выбранная для чата (для возврата после задач).
    pub chat_model: Arc<Mutex<String>>,
}

impl Core {
    /// Запускает рантайм в отдельном потоке и создаёт акторы.
    pub fn boot(paths: Paths, config: &crate::config::AppConfig, with_tasks: bool) -> Result<Arc<Self>> {
        let runtime = Runtime::new()?;
        let handle = runtime.handle().clone();
        let paths_for_actor = paths.clone();
        let chat_model = Arc::new(Mutex::new(config.model.clone()));

        let (runner, tasks) = handle.block_on(async {
            let runner = Runner::spawn(paths_for_actor.clone());
            let tasks = if with_tasks {
                Some(TaskEngine::spawn(
                    paths_for_actor.clone(),
                    runner.clone(),
                    config.clone(),
                    Arc::clone(&chat_model),
                ))
            } else {
                None
            };
            (runner, tasks)
        });

        // Держим рантайм живым в отдельном потоке на всё время работы приложения.
        thread::Builder::new()
            .name("solo-async".to_string())
            .spawn(move || {
                runtime.block_on(std::future::pending::<()>());
            })?;

        Ok(Arc::new(Self {
            handle,
            runner,
            tasks,
            chat_model,
        }))
    }

    pub fn spawn<F>(&self, future: F)
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        self.handle.spawn(future);
    }

    pub fn set_chat_model(&self, model: impl Into<String>) {
        if let Ok(mut guard) = self.chat_model.lock() {
            *guard = model.into();
        }
    }

    /// Запускает сервер с указанной моделью (без перезапуска, если уже работает).
    pub fn start(&self, model: String, params: ServerParams) {
        self.set_chat_model(model.clone());
        self.runner.ensure(model, params);
    }

    /// Принудительный горячий перезапуск с новой моделью.
    pub fn restart(&self, model: String, params: ServerParams) {
        self.set_chat_model(model.clone());
        self.runner.restart(model, params);
    }

    pub fn stop(&self) {
        self.runner.stop();
    }

    pub fn shutdown(&self) {
        if let Some(tasks) = &self.tasks {
            tasks.shutdown();
        }
        self.runner.shutdown();
    }

    pub fn set_task_config(&self, config: crate::config::AppConfig) {
        if let Some(tasks) = &self.tasks {
            tasks.set_config(config);
        }
    }
}
