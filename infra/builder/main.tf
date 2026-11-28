terraform {
  required_providers {
    aws = {
      source  = "hashicorp/aws"
      version = "6.74.0"
    }
  }
}
provider "aws" { region = "eu-central-1" }
data "aws_caller_identity" "current" {}
data "aws_ssm_parameter" "ami" {
  name = "/aws/service/ami-amazon-linux-latest/al2023-ami-kernel-default-arm64"
}
data "aws_vpc" "default" { default = true }

variable "subnet_id" {
  description = "Public subnet in the selected account's default VPC for the temporary builder."
  type        = string
  default     = null
}

data "aws_subnets" "default" {
  count = var.subnet_id == null ? 1 : 0
  filter {
    name   = "vpc-id"
    values = [data.aws_vpc.default.id]
  }
  filter {
    name   = "default-for-az"
    values = ["true"]
  }
}

data "aws_subnet" "builder" {
  id = var.subnet_id == null ? sort(data.aws_subnets.default[0].ids)[0] : var.subnet_id
}
variable "session_builder" {
  description = "Keep the ARM builder running for iterative builds via SSM; auto-stop after six hours."
  type        = bool
  default     = false
}
resource "aws_s3_bucket" "build" {
  bucket        = "matrix-g0-build-${data.aws_caller_identity.current.account_id}"
  force_destroy = true
}
resource "aws_s3_bucket_public_access_block" "build" {
  bucket                  = aws_s3_bucket.build.id
  block_public_acls       = true
  block_public_policy     = true
  ignore_public_acls      = true
  restrict_public_buckets = true
}
resource "aws_s3_object" "source" {
  bucket = aws_s3_bucket.build.id
  key    = "source/${filesha256("../../artifacts/source.tar.gz")}.tar.gz"
  source = "../../artifacts/source.tar.gz"
  etag   = filemd5("../../artifacts/source.tar.gz")
}
resource "aws_iam_role" "builder" {
  name_prefix        = "matrix-g0-builder-"
  assume_role_policy = jsonencode({ Version = "2012-10-17", Statement = [{ Effect = "Allow", Principal = { Service = "ec2.amazonaws.com" }, Action = "sts:AssumeRole" }] })
}
resource "aws_iam_role_policy" "builder" {
  role = aws_iam_role.builder.id
  policy = jsonencode({ Version = "2012-10-17", Statement = [
    { Effect = "Allow", Action = ["s3:GetObject"], Resource = var.session_builder ? "${aws_s3_bucket.build.arn}/source/*" : aws_s3_object.source.arn },
    { Effect = "Allow", Action = ["s3:PutObject"], Resource = "${aws_s3_bucket.build.arn}/results/*" }
  ] })
}
resource "aws_iam_role_policy_attachment" "session_manager" {
  count      = var.session_builder ? 1 : 0
  role       = aws_iam_role.builder.name
  policy_arn = "arn:aws:iam::aws:policy/AmazonSSMManagedInstanceCore"
}
resource "aws_iam_instance_profile" "builder" { role = aws_iam_role.builder.name }
resource "aws_security_group" "builder" {
  name_prefix = "matrix-g0-builder-"
  vpc_id      = data.aws_vpc.default.id
  egress {
    from_port   = 0
    to_port     = 0
    protocol    = "-1"
    cidr_blocks = ["0.0.0.0/0"]
  }
}
resource "aws_instance" "builder" {
  ami                                  = data.aws_ssm_parameter.ami.value
  instance_type                        = "t4g.large"
  subnet_id                            = data.aws_subnet.builder.id
  associate_public_ip_address          = true
  vpc_security_group_ids               = [aws_security_group.builder.id]
  iam_instance_profile                 = aws_iam_instance_profile.builder.name
  instance_initiated_shutdown_behavior = "stop"
  user_data_replace_on_change          = true
  # A stopped session builder has no current public IP; provider refresh can
  # represent that as false. Preserve the instance and its warm Cargo cache.
  lifecycle {
    ignore_changes = [ami, associate_public_ip_address]
    precondition {
      condition     = data.aws_subnet.builder.vpc_id == data.aws_vpc.default.id
      error_message = "The builder subnet must belong to the default VPC."
    }
  }
  metadata_options { http_tokens = "required" }
  root_block_device {
    volume_size = var.session_builder ? 40 : 24
    encrypted   = true
  }
  # Session bootstrap deliberately does not include the archive hash. Uploading a
  # new archive updates only the object, not this instance or its Cargo cache.
  user_data = var.session_builder ? templatefile("session.sh.tftpl", {
    build_command = file("build-next.sh")
    bucket        = aws_s3_bucket.build.id
    }) : templatefile("build.sh.tftpl", {
    bucket        = aws_s3_bucket.build.id
    source_key    = aws_s3_object.source.key
    source_digest = filesha256("../../artifacts/source.tar.gz")
  })
  tags       = { Name = "matrix-g0-arm-builder" }
  depends_on = [aws_iam_role_policy.builder, aws_iam_role_policy_attachment.session_manager]
}
variable "wake_session_builder" {
  description = "Start the existing session builder when it has auto-stopped."
  type        = bool
  default     = false
}

resource "aws_ec2_instance_state" "session" {
  count       = var.session_builder && var.wake_session_builder ? 1 : 0
  instance_id = aws_instance.builder.id
  state       = "running"
}

output "bucket" { value = aws_s3_bucket.build.id }
output "instance_id" { value = aws_instance.builder.id }
output "session_builder" { value = var.session_builder }
