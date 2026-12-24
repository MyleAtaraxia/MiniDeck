use crate::shared::ActionContext;
use crate::store::profiles::acquire_locks;

use serde::Serialize;

#[derive(Serialize)]
struct SendToEvent {
	event: &'static str,
	action: String,
	context: ActionContext,
	payload: serde_json::Value,
}

async fn resolve_instance(context: &ActionContext) -> Result<Option<crate::shared::ActionInstance>, anyhow::Error> {
	if context.profile == crate::minilab3::piano::GLOBAL_PIANO_PROFILE {
		return Ok(crate::minilab3::piano::get_global_instance(context).await);
	}
	let locks = acquire_locks().await;
	Ok(crate::store::profiles::get_instance(context, &locks).await?.cloned())
}

pub async fn send_to_plugin(context: ActionContext, message: serde_json::Value) -> Result<(), anyhow::Error> {
	if let Some(instance) = resolve_instance(&context).await? {
		super::send_to_plugin(
			&instance.action.plugin,
			&SendToEvent {
				event: "sendToPlugin",
				action: instance.action.uuid.clone(),
				context,
				payload: message,
			},
		)
		.await?;
	}

	Ok(())
}

pub async fn send_to_property_inspector(context: ActionContext, message: serde_json::Value) -> Result<(), anyhow::Error> {
	if let Some(instance) = resolve_instance(&context).await? {
		super::send_to_property_inspector(
			&context,
			&SendToEvent {
				event: "sendToPropertyInspector",
				action: instance.action.uuid.clone(),
				context: context.clone(),
				payload: message,
			},
		)
		.await?;
	}

	Ok(())
}

#[derive(Serialize)]
struct PropertyInspectorDidAppearEvent {
	event: &'static str,
	action: String,
	context: ActionContext,
	device: String,
}

pub async fn property_inspector_did_appear(context: ActionContext, event: &'static str) -> Result<(), anyhow::Error> {
	if let Some(instance) = resolve_instance(&context).await? {
		if instance.action.property_inspector.is_empty() {
			return Ok(());
		}
		super::send_to_plugin(
			&instance.action.plugin,
			&PropertyInspectorDidAppearEvent {
				event,
				action: instance.action.uuid.clone(),
				device: context.device.clone(),
				context,
			},
		)
		.await?;
	}

	Ok(())
}
