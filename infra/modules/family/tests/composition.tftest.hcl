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
  mock_resource "aws_lambdaweb_function" {
    defaults = { arn = "arn:aws:lambda:eu-central-1:123456789012:function:family-example" }
  }
  mock_resource "aws_lambdaweb_function_endpoint" {
    defaults = { domain_name = "origin.example.org" }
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
      aws_lambdaweb_function_revision.matrix.service_config[0].environment_variables.MATRIX_MANAGED_USERS == "true"
    )
    error_message = "The family runtime must use the managed roster and must not expose the old fixture room."
  }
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
