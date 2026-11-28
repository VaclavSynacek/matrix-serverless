terraform {
  required_providers {
    aws = { source = "hashicorp/aws" }
  }
}

variable "name" { type = string }
variable "archive" { type = string }
variable "table_name" { type = string }
variable "table_arn" { type = string }
variable "stream_arn" { type = string }
variable "server" { type = string }

resource "aws_sqs_queue" "dead" {
  name                      = "${var.name}-push-failures"
  message_retention_seconds = 1209600
  sqs_managed_sse_enabled   = true
}

resource "aws_sqs_queue" "jobs" {
  name                       = "${var.name}-push"
  message_retention_seconds  = 86400
  visibility_timeout_seconds = 6 * local.consumer_timeout_seconds
  sqs_managed_sse_enabled    = true
  redrive_policy             = jsonencode({ deadLetterTargetArn = aws_sqs_queue.dead.arn, maxReceiveCount = 5 })
}

locals {
  workers                  = toset(["dispatch", "consume"])
  consumer_timeout_seconds = 120
  roles = {
    dispatch = [
      { Effect = "Allow", Action = ["dynamodb:GetRecords", "dynamodb:GetShardIterator", "dynamodb:DescribeStream"], Resource = var.stream_arn },
      { Effect = "Allow", Action = ["dynamodb:ListStreams"], Resource = "*" },
      { Effect = "Allow", Action = ["sqs:SendMessage"], Resource = [aws_sqs_queue.jobs.arn, aws_sqs_queue.dead.arn] }
    ]
    consume = [
      { Effect = "Allow", Action = ["sqs:ReceiveMessage", "sqs:DeleteMessage", "sqs:GetQueueAttributes"], Resource = aws_sqs_queue.jobs.arn },
      { Effect = "Allow", Action = ["dynamodb:GetItem", "dynamodb:BatchGetItem", "dynamodb:Query"], Resource = var.table_arn, Condition = { "ForAllValues:StringLike" = { "dynamodb:LeadingKeys" = ["push-outbox", "push-delivery", "pushers#*", "push-owners", "private#*", "receipts#*", "room-members#*", "roster", "credential", "account-data#*", "rooms#*", "devices#*"] } } },
      { Effect = "Allow", Action = ["dynamodb:UpdateItem"], Resource = var.table_arn, Condition = { "ForAllValues:StringLike" = { "dynamodb:LeadingKeys" = ["push-delivery", "pushers#*", "push-owners"] } } }
    ]
  }
}

resource "aws_iam_role" "worker" {
  for_each           = local.workers
  name_prefix        = "${var.name}-push-${each.key}-"
  assume_role_policy = jsonencode({ Version = "2012-10-17", Statement = [{ Effect = "Allow", Principal = { Service = "lambda.amazonaws.com" }, Action = "sts:AssumeRole" }] })
}

resource "aws_cloudwatch_log_group" "worker" {
  for_each          = local.workers
  name              = "/aws/lambda/${var.name}-push-${each.key}"
  retention_in_days = 7
}

resource "aws_iam_role_policy" "worker" {
  for_each = local.workers
  role     = aws_iam_role.worker[each.key].name
  policy = jsonencode({ Version = "2012-10-17", Statement = concat(local.roles[each.key], [
    { Effect = "Allow", Action = ["logs:CreateLogStream", "logs:PutLogEvents"], Resource = "${aws_cloudwatch_log_group.worker[each.key].arn}:*" }
  ]) })
}

resource "aws_lambda_function" "worker" {
  for_each         = local.workers
  function_name    = "${var.name}-push-${each.key}"
  role             = aws_iam_role.worker[each.key].arn
  runtime          = "nodejs24.x"
  handler          = "index.${each.key}"
  filename         = var.archive
  source_code_hash = filebase64sha256(var.archive)
  timeout          = each.key == "consume" ? local.consumer_timeout_seconds : 30
  environment {
    variables = each.key == "consume" ? tomap({ MATRIX_PUSH_TABLE = var.table_name, MATRIX_PUSH_SERVER = var.server }) : tomap({ MATRIX_PUSH_QUEUE_URL = aws_sqs_queue.jobs.url })
  }
  depends_on = [aws_iam_role_policy.worker]
}

resource "aws_lambda_event_source_mapping" "outbox" {
  event_source_arn        = var.stream_arn
  function_name           = aws_lambda_function.worker["dispatch"].arn
  starting_position       = "TRIM_HORIZON"
  batch_size              = 10
  function_response_types = ["ReportBatchItemFailures"]
  filter_criteria {
    filter {
      pattern = jsonencode({ eventName = ["INSERT"], dynamodb = { Keys = { pk = { S = ["push-outbox"] } } } })
    }
  }
  destination_config {
    on_failure { destination_arn = aws_sqs_queue.dead.arn }
  }
  maximum_retry_attempts = 8
}

resource "aws_lambda_event_source_mapping" "delivery" {
  event_source_arn        = aws_sqs_queue.jobs.arn
  function_name           = aws_lambda_function.worker["consume"].arn
  batch_size              = 1
  function_response_types = ["ReportBatchItemFailures"]
}

output "enabled" {
  value      = true
  depends_on = [aws_lambda_event_source_mapping.outbox, aws_lambda_event_source_mapping.delivery]
}
