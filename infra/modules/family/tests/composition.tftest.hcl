mock_provider "aws" {
  mock_data "aws_caller_identity" {
    defaults = { account_id = "123456789012" }
  }
  mock_resource "aws_s3_bucket" {
    defaults = { id = "family-example-test-bucket" }
  }
  mock_resource "aws_iam_role" {
    defaults = { arn = "arn:aws:iam::123456789012:role/family-example" }
  }
  mock_resource "aws_s3_object" {
    defaults = { version_id = "mock-retained-version" }
  }
  mock_resource "aws_lambdaweb_function" {
    defaults = { arn = "arn:aws:lambda:eu-central-1:123456789012:function:family-example" }
  }
  mock_resource "aws_lambdaweb_function_endpoint" {
    defaults = { domain_name = "origin.example.org" }
  }
  mock_resource "aws_dynamodb_table" {
    defaults = { arn = "arn:aws:dynamodb:eu-central-1:123456789012:table/family-example-matrix", stream_arn = "arn:aws:dynamodb:eu-central-1:123456789012:table/family-example-matrix/stream/2026-01-01T00:00:00.000" }
  }
  mock_resource "aws_sqs_queue" {
    defaults = { arn = "arn:aws:sqs:eu-central-1:123456789012:family-example-push" }
  }
  mock_resource "aws_lambda_function" {
    defaults = { arn = "arn:aws:lambda:eu-central-1:123456789012:function:family-example-push" }
  }
  mock_resource "aws_cloudfront_distribution" {
    defaults = { domain_name = "edge.cloudfront.net", hosted_zone_id = "Z2FDTNDATAQYW2" }
  }
}

variables {
  name            = "family-example"
  hostname        = "chat.example.org"
  certificate_arn = "arn:aws:acm:us-east-1:123456789012:certificate/12345678-1234-1234-1234-123456789012"
  # The mock test checks the artifact wiring without uploading or executing it.
  archive = "main.tf"
  users = {
    alice = { display_name = "Alice" }
  }
}

run "managed_family_plan" {
  command = plan

  assert {
    condition     = output.public_url == "https://chat.example.org" && output.table_name == "family-example-matrix"
    error_message = "The user-facing Matrix identity and durable table must match the configuration."
  }

  assert {
    condition     = output.push_failure_monitor == null
    error_message = "Push monitoring must not exist when push is disabled."
  }

  assert {
    condition     = length(aws_route53_record.matrix) == 0
    error_message = "DNS must remain unmanaged unless a hosted-zone ID was supplied."
  }

  assert {
    condition     = aws_lambdaweb_function_endpoint.matrix.auth_type == "IamAuth"
    error_message = "The Lambda Web Function must not expose a public origin."
  }

  assert {
    condition = (
      aws_lambdaweb_function_revision.matrix.service_config[0].environment_variables.MATRIX_DM_SERVER == "chat.example.org" &&
      aws_lambdaweb_function_revision.matrix.service_config[0].environment_variables.MATRIX_DISABLE_DM_FIXTURE == "true" &&
      aws_lambdaweb_function_revision.matrix.service_config[0].environment_variables.MATRIX_MANAGED_USERS == "true" &&
      aws_lambdaweb_function_revision.matrix.service_config[0].environment_variables.MATRIX_ADVERTISE_SIMPLIFIED_SLIDING_SYNC == "false"
    )
    error_message = "The family runtime must use the managed roster and must not expose the old fixture room."
  }
}

run "push_worker_plan" {
  command = plan
  variables {
    push_archive                      = "main.tf"
    advertise_simplified_sliding_sync = true
  }
  assert {
    condition = (
      aws_lambdaweb_function_revision.matrix.service_config[0].environment_variables.MATRIX_ADVERTISE_SIMPLIFIED_SLIDING_SYNC == "true" &&
      aws_lambdaweb_function_revision.matrix.service_config[0].environment_variables.MATRIX_PUSH_OUTBOX_ENABLED == "true" &&
      aws_lambdaweb_function_revision.matrix.service_config[0].environment_variables.MATRIX_PUSH_GATEWAY_URL == "https://matrix.org/_matrix/push/v1/notify"
    )
    error_message = "The optional worker must enable the outbox and the exact Element gateway."
  }
  assert {
    condition     = output.push_failure_monitor.alarm_name == null && output.push_failure_monitor.gateway_failure_alarm_name == null
    error_message = "Push alone must not provision billable alarms."
  }
}

run "optional_push_alarms_plan" {
  command = plan
  variables {
    push_archive         = "main.tf"
    enable_push_alarms   = true
    push_alarm_topic_arn = "arn:aws:sns:eu-central-1:123456789012:family-alerts"
  }
  assert {
    condition = (
      output.push_failure_monitor.alarm_name == "${var.name}-push-dead-letter" &&
      output.push_failure_monitor.gateway_failure_alarm_name == "${var.name}-push-gateway-failure"
    )
    error_message = "Push deployments must expose separate retry exhaustion and gateway failure alarms."
  }
}

run "retain_rollback_without_serving_it" {
  command = plan
  variables { rollback_archive = "tests/composition.tftest.hcl" }
  assert {
    condition     = aws_lambdaweb_function_revision.matrix.build_config[0].code_config[0].s3_object[0].key == "native/${filesha256("main.tf")}.zip"
    error_message = "Retaining a rollback archive must not change which release serves requests."
  }
}

run "rollback_plan" {
  command = plan
  variables {
    rollback_archive = "tests/composition.tftest.hcl"
    use_rollback     = true
  }
  assert {
    condition = (
      aws_lambdaweb_function_revision.rollback[0].build_config[0].code_config[0].s3_object[0].key == "native/rollback/${filesha256("tests/composition.tftest.hcl")}.zip" &&
      aws_lambdaweb_function_revision.matrix.service_config[0].environment_variables.MATRIX_DM_SERVER == "chat.example.org" &&
      aws_lambdaweb_function_revision.matrix.service_config[0].environment_variables.MATRIX_DM_TABLE == "family-example-matrix"
    )
    error_message = "Rollback must serve the previous artifact without changing the Matrix identity or table."
  }
}

run "reject_rollback_without_archive" {
  command = plan
  variables { use_rollback = true }
  expect_failures = [aws_lambdaweb_function_endpoint.matrix]
}

run "reject_non_dns_matrix_identity" {
  command = plan
  variables { hostname = "chat.example.org:8448" }
  expect_failures = [var.hostname]
}

run "managed_dns_plan" {
  command = plan
  variables { route53_zone_id = "Z01234567890123456789" }

  assert {
    condition = (
      aws_route53_record.matrix[0].name == "chat.example.org" &&
      aws_route53_record.matrix[0].type == "A" &&
      aws_route53_record.matrix[0].alias[0].name == "edge.cloudfront.net"
    )
    error_message = "The configured hostname must alias the CloudFront distribution."
  }
}
